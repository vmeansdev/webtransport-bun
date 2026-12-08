import {
	type TicketStoreHost,
	WasmEndpoint,
	type WasmModule,
	type WasmSessionEvents,
} from "../backend-wasm.js";
import { E_SESSION_CLOSED } from "../errors.js";
import type { WtCloseInfo } from "../shared.js";
import type { MetricsSnapshot } from "../types.js";
import type { UdpTransport } from "../wasm-relay.js";
import { WasmTransportManagerBase } from "./manager-base.js";
import { makeManagedEndpoint } from "./manager-ops.js";
import {
	buildManagerMetricsSnapshot,
	closeManagerResources,
	dumpManagerTickets,
	hydrateManagerTickets,
	persistManagerTicketsOnClose,
	readManagerTlsSnapshot,
	updateManagerTls,
	type WasmUpdateTlsOptions,
} from "./manager-tls.js";
import {
	type WasmNormalizedEndpointOptions,
	wasmOperationError,
} from "./options-defaults.js";
import { PENDING_SESSION_ID } from "./reservations.js";
import type { WasmSession } from "./session.js";

/**
 * Owns one wasm endpoint and routes its events to per-connection sessions and
 * per-handle streams. Used for both the client (single session) and server
 * (one session per accepted connection) facades.
 */
export class WasmTransportManager extends WasmTransportManagerBase {
	private constructor(
		isServer: boolean,
		onSession: ((session: WasmSession) => void) | null,
		options: WasmNormalizedEndpointOptions,
		makeEndpoint: (events: WasmSessionEvents) => WasmEndpoint,
		ticketStore: TicketStoreHost | null = null,
	) {
		super(isServer, onSession, options, makeEndpoint, ticketStore);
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
			isServer,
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
		return new WasmTransportManager(true, onSession, options, (events) =>
			WasmEndpoint.adopt(wasm, udp, eid, events),
		);
	}

	connectClient(authority: string): WasmSession {
		const conn = this.endpoint.connect(authority);
		if (conn <= 0) {
			// wt_connect returns a non-positive sentinel for a closed endpoint,
			// server endpoint, or rejected params. No
			// Rust connection exists, so `ready` would hang. Fail it eagerly.
			const detail = this.endpoint.takeLastError();
			this.emitLog("handshake_failed", { stage: "connectClient", detail });
			throw wasmOperationError(
				detail,
				E_SESSION_CLOSED,
				"wasm connect failed because the endpoint rejected the connection",
			);
		}
		this.liveClientConns.add(conn);
		return this.ensureSession(conn, PENDING_SESSION_ID);
	}

	/** True once {@link close} has started; a closed manager is never reused. */
	get isClosed(): boolean {
		return this.closeStarted;
	}

	/** Sessions currently tracked (pending or established) on this endpoint. */
	get activeSessionCount(): number {
		return this.sessions.size;
	}

	/** @internal Run `listener` once when {@link close} starts. */
	onClosed(listener: () => void): void {
		if (this.closeStarted) listener();
		else this.closeListeners.add(listener);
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
		this.lastAuthority = authority;
		return hydrateManagerTickets({
			endpoint: this.endpoint,
			ticketStore: this.ticketStore,
			options: this.options,
			authority,
			emitLog: (type, fields) => this.emitLog(type, fields),
			reportResourceError: (err) => this._reportResourceError(err),
		});
	}

	rememberAuthority(authority: string): void {
		this.lastAuthority = authority;
	}

	async dumpTicketsToHost(authority: string): Promise<boolean> {
		return dumpManagerTickets({
			endpoint: this.endpoint,
			ticketStore: this.ticketStore,
			options: this.options,
			authority,
		});
	}

	metricsSnapshot(): MetricsSnapshot {
		return buildManagerMetricsSnapshot({
			endpoint: this.endpoint,
			sessionsActive: this.sessions.size,
			streamsActive: this.streams.size,
			datagramsIn: this.datagramsIn,
			datagramsOut: this.datagramsOut,
			datagramsDropped: this.datagramsDropped,
			queuedBytesGlobal: this.reservations.hostQueuedBytesGlobal,
			backpressureWaitCount: this.backpressureWaitCount,
			backpressureTimeoutCount: this.backpressureTimeoutCount,
		});
	}

	/** Optional ops logging (Phase 7). */
	setLog(
		log: ((event: { type: string; [k: string]: unknown }) => void) | null,
		debug = false,
	): void {
		this.logFn = log;
		this.debugLog = debug;
	}

	/** @internal Structured ops logging (Phase 7); also called from {@link WasmSession}. */
	emitLog(type: string, fields: Record<string, unknown> = {}): void {
		if (!this.logFn) return;
		// Only raw PEM material is sensitive here — derived hashes like
		// `defaultCertHashBase64` are already handed to clients for pinning,
		// so a naive "cert"/"key" substring match would over-redact them.
		const event = this.debugLog
			? { type, ...fields }
			: {
					type,
					...Object.fromEntries(
						Object.entries(fields).filter(([k]) => !/pem$/i.test(k)),
					),
				};
		try {
			this.logFn(event);
		} catch {
			/* ignore logger failures */
		}
	}

	/** @internal Signal WT_DRAIN_SESSION for one established session. */
	drainSession(session: WasmSession): boolean {
		if (session.sessionId === PENDING_SESSION_ID) return false;
		return this.endpoint.drainSession(session.conn, session.sessionId);
	}

	/**
	 * @internal Close one session over its CONNECT stream; the QUIC connection
	 * survives for any sibling sessions.
	 */
	closeSession(session: WasmSession, info?: WtCloseInfo): void {
		if (session.sessionId === PENDING_SESSION_ID) {
			this.endpoint.closeConn(
				session.conn,
				info?.code ?? 0,
				info?.reason ?? "",
			);
			return;
		}
		this.endpoint.closeSession(
			session.conn,
			session.sessionId,
			info?.code ?? 0,
			info?.reason ?? "",
		);
	}

	/** Take ownership of a transport so {@link close} releases its socket. */
	ownTransport(udp: UdpTransport): void {
		this.ownedTransport = udp;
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
		this.closeStarted = true;
		const authority = this.lastAuthority;
		const persisted = persistManagerTicketsOnClose({
			ticketStore: this.ticketStore,
			options: this.options,
			lastAuthority: authority,
			dumpTickets: (auth) => this.dumpTicketsToHost(auth),
			emitLog: (t, f) => this.emitLog(t, f),
			reportResourceError: (err) => this._reportResourceError(err),
		});
		this.emitLog("endpoint_close", { authority });
		closeManagerResources({
			endpoint: this.endpoint,
			sessions: this.sessions,
			streams: this.streams,
			streamSessionIds: this.streamSessionIds,
			failedPendingOpens: this.failedPendingOpens,
			hostReservations: this.reservations.hostReservations,
			closeListeners: this.closeListeners,
			takeOwnedTransport: () => {
				const transport = this.ownedTransport;
				this.ownedTransport = null;
				return transport;
			},
			captureSnapshot: () => {
				this.reservations.closeResourceSnapshot ??=
					this.reservations._currentResourceSnapshot();
			},
			reportError: (err) => this._reportResourceError(err),
		});
		return persisted;
	}

	async updateTls(tls: WasmUpdateTlsOptions): Promise<void> {
		return updateManagerTls(this.endpoint, tls, (type, fields) =>
			this.emitLog(type, fields),
		);
	}

	tlsSnapshot() {
		return readManagerTlsSnapshot(this.endpoint);
	}
}
