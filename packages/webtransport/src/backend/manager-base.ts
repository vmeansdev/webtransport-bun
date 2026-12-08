import type {
	TicketStoreHost,
	WasmEndpoint,
	WasmEndpointConstructorOptions,
	WasmModule,
	WasmSessionEvents,
} from "../backend-wasm.js";
import {
	E_HANDSHAKE_TIMEOUT,
	E_LIMIT_EXCEEDED,
	E_QUEUE_FULL,
	E_RATE_LIMITED,
	E_SESSION_CLOSED,
	E_STREAM_RESET,
	type WebTransportError,
} from "../errors.js";
import type { UdpTransport } from "../wasm-relay.js";
import type { WasmTransportManager } from "./manager.js";
import { buildManagerSessionEvents } from "./manager-events.js";
import {
	computeEffectiveMaxDatagramSize,
	makeManagedEndpoint,
	mapDatagramSendError,
	mapStreamWriteError,
	openAdditionalWasmSession,
} from "./manager-ops.js";
import { ManagerReservationBook } from "./manager-reservations.js";
import { normalizeWasmEndpointOptions } from "./options.js";
import {
	type WasmEndpointOptions,
	type WasmNormalizedEndpointOptions,
	wasmOperationError,
} from "./options-defaults.js";
import { sessionKey, type WasmPayloadReservation } from "./reservations.js";
import { WasmSession } from "./session.js";
import { WasmStream } from "./stream.js";

export abstract class WasmTransportManagerBase {
	readonly endpoint: WasmEndpoint;
	/** @internal */ readonly sessions = new Map<string, WasmSession>();
	/** @internal */ readonly failedPendingOpens = new Map<string, string>();
	/** @internal */ readonly streamSessionIds = new Map<
		number,
		{ conn: number; sessionId: bigint }
	>();
	/** @internal */ readonly streams = new Map<number, WasmStream>();
	/** @internal */ readonly onSession: ((session: WasmSession) => void) | null;
	protected ownedTransport: UdpTransport | null = null;
	readonly options: WasmNormalizedEndpointOptions;
	readonly ticketStore: TicketStoreHost | null;
	protected lastAuthority: string | null = null;
	/** @internal */ closeStarted = false;
	protected readonly closeListeners = new Set<() => void>();
	/** @internal */ readonly liveClientConns = new Set<number>();
	/** @internal */ releaseWhenIdle = false;
	protected readonly reservations: ManagerReservationBook;
	protected datagramsIn = 0;
	protected datagramsOut = 0;
	protected datagramsDropped = 0;
	protected backpressureWaitCount = 0;
	protected backpressureTimeoutCount = 0;
	protected logFn:
		| ((event: { type: string; [k: string]: unknown }) => void)
		| null = null;
	protected debugLog = false;
	onCallbackError: ((err: unknown) => void) | null = null;

	protected constructor(
		_isServer: boolean,
		onSession: ((session: WasmSession) => void) | null,
		options: WasmNormalizedEndpointOptions,
		makeEndpoint: (events: WasmSessionEvents) => WasmEndpoint,
		ticketStore: TicketStoreHost | null = null,
	) {
		this.onSession = onSession;
		this.options = options;
		this.ticketStore = ticketStore;
		this.reservations = new ManagerReservationBook(this);
		const events = buildManagerSessionEvents(
			this as unknown as WasmTransportManager,
		);
		this.endpoint = makeEndpoint(events);
		this.endpoint.onError = (err) => {
			if (this.onCallbackError) this.onCallbackError(err);
			else console.error("wasm transport: event callback threw:", err);
		};
	}

	/** @internal */
	_adoptHostReservation(
		conn: number,
		stream: number | undefined,
		token: number,
		bytes: number,
		fin = false,
		sessionId?: bigint,
	): WasmPayloadReservation | undefined {
		return this.reservations._adoptHostReservation(
			conn,
			stream,
			token,
			bytes,
			fin,
			sessionId,
		);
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
	_releaseConnectionHostReservations(conn: number): void {
		this.reservations._releaseConnectionHostReservations(conn);
	}

	/** @internal */
	_releaseSessionHostReservations(conn: number, sessionId: bigint): void {
		this.reservations._releaseSessionHostReservations(conn, sessionId);
	}

	/** @internal */
	_sessionQueuedBytes(conn: number, sessionId: bigint): number {
		return this.reservations._sessionQueuedBytes(conn, sessionId);
	}

	/** @internal */
	abstract emitLog(type: string, fields?: Record<string, unknown>): void;
	abstract close(): Promise<void>;

	_datagramSendError(conn: number, sessionId: bigint): WebTransportError {
		return mapDatagramSendError(
			this.endpoint,
			this.sessions,
			this,
			conn,
			sessionId,
		);
	}

	_effectiveMaxDatagramSize(
		conn: number,
		sessionId: bigint,
		configured: number,
	): number {
		return computeEffectiveMaxDatagramSize(
			this.endpoint,
			conn,
			sessionId,
			configured,
		);
	}

	_streamWriteError(conn: number, sessionId?: bigint): WebTransportError {
		return mapStreamWriteError(
			this.endpoint,
			this.sessions,
			this,
			conn,
			sessionId,
		);
	}

	/** @internal */ ensureSession(conn: number, sessionId: bigint): WasmSession {
		const key = sessionKey(conn, sessionId);
		let s = this.sessions.get(key);
		if (!s) {
			s = new WasmSession(
				this as unknown as WasmTransportManager,
				conn,
				sessionId,
				this.options.limits.maxDatagramSize,
			);
			this.sessions.set(key, s);
		}
		return s;
	}

	async openSession(conn: number): Promise<WasmSession> {
		return openAdditionalWasmSession({
			endpoint: this.endpoint,
			options: this.options,
			sessions: this.sessions,
			failedPendingOpens: this.failedPendingOpens,
			ensureSession: this.ensureSession.bind(this),
			logger: this,
			conn,
		});
	}

	openStream(session: WasmSession, bidi: boolean): WasmStream {
		const handle = this.endpoint.openStream(
			session.conn,
			session.sessionId,
			bidi,
		);
		if (handle < 0) {
			const detail = this.endpoint.takeLastError();
			throw wasmOperationError(
				detail,
				E_SESSION_CLOSED,
				"openStream failed because the session is unavailable",
			);
		}
		const ws = new WasmStream(
			this as unknown as WasmTransportManager,
			session.conn,
			handle,
			bidi,
			false,
		);
		this.streams.set(handle, ws);
		this.streamSessionIds.set(handle, {
			conn: session.conn,
			sessionId: session.sessionId,
		});
		return ws;
	}

	/** @internal Remove a stream whose both halves are complete. */
	_releaseStream(handle: number): void {
		this.streams.delete(handle);
		this.streamSessionIds.delete(handle);
	}

	/** @internal Aggregate one session's outbound datagram send for {@link metricsSnapshot}. */
	_recordDatagramOut(): void {
		this.datagramsOut += 1;
	}
	/** @internal Aggregate one session's inbound datagram delivery for {@link metricsSnapshot}. */
	_recordDatagramIn(): void {
		this.datagramsIn += 1;
	}
	/** @internal Aggregate one session's dropped inbound datagram for {@link metricsSnapshot}. */
	_recordDatagramDropped(): void {
		this.datagramsDropped += 1;
	}

	/** @internal Count live (not yet released) streams belonging to one session. */
	_activeStreamCount(conn: number, sessionId: bigint): number {
		let count = 0;
		for (const [handle, owner] of this.streamSessionIds) {
			if (owner.conn !== conn || owner.sessionId !== sessionId) continue;
			if (this.streams.has(handle)) count += 1;
		}
		return count;
	}
}
