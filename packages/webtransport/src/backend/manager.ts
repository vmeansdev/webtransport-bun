import {
	type TicketStoreHost,
	WasmEndpoint,
	type WasmModule,
	type WasmSessionEvents,
} from "../backend-wasm.js";
import type { WebTransportError } from "../errors.js";
import type { WtCloseInfo } from "../shared.js";
import type { MetricsSnapshot } from "../types.js";
import type { UdpTransport } from "../wasm-relay.js";
import { buildManagerSessionEvents } from "./manager-events.js";
import { ManagerLifecycle } from "./manager-lifecycle.js";
import { type ManagerLogFn, ManagerLogger } from "./manager-logger.js";
import { ManagerMetrics } from "./manager-metrics.js";
import {
	computeEffectiveMaxDatagramSize,
	makeManagedEndpoint,
	mapDatagramSendError,
	mapStreamWriteError,
} from "./manager-ops.js";
import { ManagerReservationBook } from "./manager-reservations.js";
import { ManagerSessions } from "./manager-sessions.js";
import { ManagerStreamRegistry } from "./manager-streams.js";
import {
	readManagerTlsSnapshot,
	updateManagerTls,
	type WasmUpdateTlsOptions,
} from "./manager-tls.js";
import type { WasmNormalizedEndpointOptions } from "./options-defaults.js";
import type { WasmPayloadReservation } from "./reservations.js";
import { WasmSession } from "./session.js";
import { WasmStream } from "./stream.js";

/**
 * Owns one wasm endpoint and routes its events to per-connection sessions and
 * per-handle streams. Used for both the client (single session) and server
 * (one session per accepted connection) facades.
 */
export class WasmTransportManager {
	readonly endpoint: WasmEndpoint;
	readonly options: WasmNormalizedEndpointOptions;
	readonly ticketStore: TicketStoreHost | null;
	/** @internal */ readonly onSession: ((session: WasmSession) => void) | null;
	/** @internal */ releaseWhenIdle = false;
	/** @internal */ readonly reservations: ManagerReservationBook;
	onCallbackError: ((err: unknown) => void) | null = null;
	/** @internal */ readonly sessionBook = new ManagerSessions(
		this,
		(conn, sessionId, maxDatagramSize) =>
			new WasmSession(this, conn, sessionId, maxDatagramSize),
	);
	/** @internal */ readonly streamRegistry = new ManagerStreamRegistry(
		this,
		(conn, handle, bidi, incoming) =>
			new WasmStream(this, conn, handle, bidi, incoming),
	);
	private readonly metrics = new ManagerMetrics(this);
	private readonly logger = new ManagerLogger();
	private readonly lifecycle = new ManagerLifecycle(this);

	private constructor(
		onSession: ((session: WasmSession) => void) | null,
		options: WasmNormalizedEndpointOptions,
		makeEndpoint: (events: WasmSessionEvents) => WasmEndpoint,
		ticketStore: TicketStoreHost | null = null,
	) {
		this.onSession = onSession;
		this.options = options;
		this.ticketStore = ticketStore;
		this.reservations = new ManagerReservationBook(this);
		const events = buildManagerSessionEvents(this);
		this.endpoint = makeEndpoint(events);
		this.endpoint.onError = (err) => {
			if (this.onCallbackError) this.onCallbackError(err);
			else console.error("wasm transport: event callback threw:", err);
		};
	}

	static create(
		wasm: WasmModule,
		udp: UdpTransport,
		isServer: boolean,
		addr: string,
		peerAddr: string,
		onSession: ((session: WasmSession) => void) | null,
		options: WasmNormalizedEndpointOptions,
		certHashesBase64?: string,
		ticketStore: TicketStoreHost | null = null,
		caPem?: string,
	): WasmTransportManager {
		return new WasmTransportManager(
			onSession,
			options,
			(events) =>
				makeManagedEndpoint({
					wasm,
					udp,
					isServer,
					addr,
					peerAddr,
					options,
					events,
					certHashesBase64,
					caPem,
				}),
			ticketStore,
		);
	}

	static adopt(
		wasm: WasmModule,
		udp: UdpTransport,
		eid: number,
		onSession: (session: WasmSession) => void,
		options: WasmNormalizedEndpointOptions,
	): WasmTransportManager {
		return new WasmTransportManager(onSession, options, (events) =>
			WasmEndpoint.adopt(wasm, udp, eid, events),
		);
	}

	connectClient(authority: string): WasmSession {
		return this.sessionBook.connect(authority);
	}

	/** True once {@link close} has started; a closed manager is never reused. */
	get isClosed(): boolean {
		return this.lifecycle.closeStarted;
	}

	/** Sessions currently tracked (pending or established) on this endpoint. */
	get activeSessionCount(): number {
		return this.sessionBook.sessions.size;
	}

	/** @internal Run `listener` once when {@link close} starts. */
	onClosed(listener: () => void): void {
		this.lifecycle.onClosed(listener);
	}

	/**
	 * @internal Close this client manager (and release the transport it owns)
	 * as soon as it has no QUIC connection left. For managers that are not
	 * pooled: the engine ends a connection one handshake timeout after its last
	 * session, so a script that only closes its session can exit.
	 */
	_releaseWhenIdle(): void {
		this.releaseWhenIdle = true;
	}

	/**
	 * Hydrate opaque client tickets from {@link ticketStore} before connect.
	 * No-op when no host is configured or the key is empty.
	 */
	async hydrateTicketsFromHost(authority: string): Promise<boolean> {
		return this.lifecycle.hydrateTickets(authority);
	}

	rememberAuthority(authority: string): void {
		this.lifecycle.rememberAuthority(authority);
	}

	async dumpTicketsToHost(authority: string): Promise<boolean> {
		return this.lifecycle.dumpTickets(authority);
	}

	metricsSnapshot(): MetricsSnapshot {
		return this.metrics.snapshot();
	}

	/** Optional ops logging (Phase 7). */
	setLog(log: ManagerLogFn | null, debug = false): void {
		this.logger.set(log, debug);
	}

	/** @internal Structured ops logging (Phase 7); also called from {@link WasmSession}. */
	emitLog(type: string, fields: Record<string, unknown> = {}): void {
		this.logger.emit(type, fields);
	}

	/** @internal Signal WT_DRAIN_SESSION for one established session. */
	drainSession(session: WasmSession): boolean {
		return this.sessionBook.drain(session);
	}

	/**
	 * @internal Close one session over its CONNECT stream; the QUIC connection
	 * survives for any sibling sessions.
	 */
	closeSession(session: WasmSession, info?: WtCloseInfo): void {
		this.sessionBook.close(session, info);
	}

	/** Take ownership of a transport so {@link close} releases its socket. */
	ownTransport(udp: UdpTransport): void {
		this.lifecycle.ownTransport(udp);
	}

	/**
	 * Persist any 0-RTT ticket for the last authority. Runs first in
	 * {@link close} because `dumpClientTicket` reads wasm state that
	 * `finishClose` frees; only the host `put` is asynchronous.
	 *
	 * The returned promise always carries a handler, so a caller that ignores
	 * it cannot raise an unhandled rejection, and it still rejects for a caller
	 * that awaits {@link close}.
	 */
	close(): Promise<void> {
		return this.lifecycle.close();
	}

	async updateTls(tls: WasmUpdateTlsOptions): Promise<void> {
		return updateManagerTls(this.endpoint, tls, (type, fields) =>
			this.emitLog(type, fields),
		);
	}

	tlsSnapshot() {
		return readManagerTlsSnapshot(this.endpoint);
	}

	/** @internal */
	_adoptHostReservation(
		...args: Parameters<ManagerReservationBook["_adoptHostReservation"]>
	): WasmPayloadReservation | undefined {
		return this.reservations._adoptHostReservation(...args);
	}

	/** @internal */
	_reportResourceError(error: unknown): void {
		this.reservations._reportResourceError(error);
	}

	takeResourceError(): string {
		return this.reservations.takeResourceError();
	}

	resourceSnapshot() {
		return this.reservations.resourceSnapshot();
	}

	/** @internal */
	_sessionQueuedBytes(conn: number, sessionId: bigint): number {
		return this.reservations._sessionQueuedBytes(conn, sessionId);
	}

	/** @internal */
	_datagramSendError(conn: number, sessionId: bigint): WebTransportError {
		return mapDatagramSendError(this, conn, sessionId);
	}

	/** @internal */
	_effectiveMaxDatagramSize(
		conn: number,
		sessionId: bigint,
		configured: number,
	): number {
		return computeEffectiveMaxDatagramSize(this, conn, sessionId, configured);
	}

	/** @internal */
	_streamWriteError(conn: number, sessionId?: bigint): WebTransportError {
		return mapStreamWriteError(this, conn, sessionId);
	}

	async openSession(conn: number): Promise<WasmSession> {
		return this.sessionBook.open(conn);
	}

	/** @internal */
	openStream(session: WasmSession, bidi: boolean): WasmStream {
		return this.streamRegistry.open(session, bidi);
	}

	/** @internal Remove a stream whose both halves are complete. */
	_releaseStream(handle: number): void {
		this.streamRegistry.release(handle);
	}

	/** @internal Aggregate one session's outbound datagram send for {@link metricsSnapshot}. */
	_recordDatagramOut(): void {
		this.metrics.recordDatagramOut();
	}
	/** @internal Aggregate one session's inbound datagram delivery for {@link metricsSnapshot}. */
	_recordDatagramIn(): void {
		this.metrics.recordDatagramIn();
	}
	/** @internal Aggregate one session's dropped inbound datagram for {@link metricsSnapshot}. */
	_recordDatagramDropped(): void {
		this.metrics.recordDatagramDropped();
	}

	/** @internal Count live (not yet released) streams belonging to one session. */
	_activeStreamCount(conn: number, sessionId: bigint): number {
		return this.streamRegistry.activeCount(conn, sessionId);
	}
}
