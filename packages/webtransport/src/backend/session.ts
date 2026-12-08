import { toUint8Array } from "../buffer-source.js";
import { normalizeCloseInfo, validateCloseInfo } from "../close-info.js";
import {
	E_QUEUE_FULL,
	E_SESSION_CLOSED,
	WebTransportError,
} from "../errors.js";
import { assertKnownKeys } from "../options.js";
import type { WtCloseInfo } from "../shared.js";
import type {
	SessionMetricsSnapshot,
	WebTransportCongestionControl,
} from "../types.js";
import type { WasmTransportManager } from "./manager.js";
import { DATAGRAM_BUDGET_FULL } from "./manager-datagram-waiters.js";
import {
	computeEffectiveMaxDatagramSize,
	mapDatagramSendError,
} from "./manager-ops.js";
import { wasmOperationError } from "./options-defaults.js";
import type {
	ReservationDeliveryOptions,
	WasmPayloadReservation,
} from "./reservations.js";
import { SessionInboundQueues } from "./session-inbound.js";
import { sessionConnectionStats } from "./session-stats.js";
import type { WasmStream } from "./stream.js";
import type { WasmConnectionStats } from "./unified.js";

/** A WebTransport session (one QUIC connection) through the wasm facade. */
export class WasmSession {
	/** Resolves once established; REJECTS if the connection fails first. */
	readonly ready: Promise<void>;
	/** Resolves with close info after establishment, rejects if connect fails. */
	readonly closed: Promise<WtCloseInfo>;
	/**
	 * Resolves when the peer sends WT_DRAIN_SESSION, or when this side starts
	 * closing. Draining is advisory: the session keeps working until it closes.
	 */
	readonly draining: Promise<void>;
	private resolveReady!: () => void;
	private rejectReady!: (err: Error) => void;
	private resolveClosed!: (info: WtCloseInfo) => void;
	private resolveDraining!: () => void;
	private rejectClosed!: (err: Error) => void;
	private isClosed = false;
	private closeRequested = false;
	private localCloseInfo: WtCloseInfo | null = null;
	private established = false;
	private readonly inbound: SessionInboundQueues;
	private datagramsInCount = 0;
	private datagramsOutCount = 0;
	/** Inbound datagrams dropped above the endpoint, for getStats(). */
	private datagramsDroppedCount = 0;

	/** @experimental Wasm engine internals; may change in a 1.x minor (docs/SPEC.md, "Experimental surfaces"). */
	constructor(
		private mgr: WasmTransportManager,
		/** @experimental Wasm engine internals; may change in a 1.x minor (docs/SPEC.md, "Experimental surfaces"). */
		readonly conn: number,
		private _sessionId: bigint,
		private readonly configuredMaxDatagramSize: number,
	) {
		this.ready = new Promise((res, rej) => {
			this.resolveReady = res;
			this.rejectReady = rej;
		});
		// A failed connect rejects `ready`; fire-and-forget consumers that only
		// use `closed` must not die of an unhandled rejection.
		this.ready.catch(() => {});
		this.closed = new Promise((res, rej) => {
			this.resolveClosed = res;
			this.rejectClosed = rej;
		});
		this.closed.catch(() => {});
		this.draining = new Promise((res) => {
			this.resolveDraining = res;
		});
		this.inbound = new SessionInboundQueues(mgr, () =>
			this.recordDatagramDropped(),
		);
	}

	get sessionId(): bigint {
		return this._sessionId;
	}

	/** Endpoint backpressure timeout used by waitUntilAvailable stream opens. */
	get backpressureTimeoutMs(): number {
		return this.mgr.options.limits.backpressureTimeoutMs;
	}

	/** @internal True once the session is fully closed. */
	get _ended(): boolean {
		return this.isClosed;
	}

	/** True once close was requested or the session is fully closed. */
	get isClosingOrClosed(): boolean {
		return this.isClosed || this.closeRequested;
	}

	/**
	 * Remote address of this session's connection, matching the native
	 * `ServerSession.peer` shape. Falls back to `0.0.0.0:0` once the connection
	 * is gone, or on a wasm package predating the `wt_conn_peer` export.
	 */
	get peer(): { ip: string; port: number } {
		return this.mgr.endpoint.connPeer(this.conn) ?? { ip: "0.0.0.0", port: 0 };
	}

	/** The congestion control this session's endpoint was created with. */
	get congestionControl(): WebTransportCongestionControl {
		return this.mgr.options.congestionControl ?? "default";
	}

	/** Quinn connection stats for W3C getStats(). */
	connectionStats(): WasmConnectionStats {
		return sessionConnectionStats(
			this.mgr.endpoint.connStats(this.conn, this.sessionId),
			this.datagramsDroppedCount,
		);
	}

	/** @internal Bind the real CONNECT stream id once SessionEstablished arrives. */
	_bindSessionId(sessionId: bigint): void {
		this._sessionId = sessionId;
	}

	/**
	 * Effective per-session cap on inbound bytes this session may retain
	 * (`limits.maxQueuedBytesPerSession`). Consumers that queue on top of the
	 * session, such as the W3C facade, keep their own bound within it.
	 */
	get maxQueuedBytesPerSession(): number {
		return this.mgr.options.limits.maxQueuedBytesPerSession;
	}

	get maxDatagramSize(): number {
		return computeEffectiveMaxDatagramSize(
			this.mgr,
			this.conn,
			this.sessionId,
			this.configuredMaxDatagramSize,
		);
	}

	/** Whether this connection has 0-RTT keys (ticket present). Default-off endpoints stay false. */
	get has0Rtt(): boolean {
		return this.mgr.endpoint.has0Rtt(this.conn);
	}

	/** Whether the peer accepted 0-RTT for this connection. */
	get accepted0Rtt(): boolean {
		return this.mgr.endpoint.accepted0Rtt(this.conn);
	}

	async sendDatagram(source: Uint8Array): Promise<void> {
		const data = toUint8Array(source);
		this.assertOpen("send a datagram");
		if (data.byteLength > this.maxDatagramSize) {
			this.mgr.emitLog("limit_exceeded", {
				context: "sendDatagram",
				detail: "maxDatagramSize exceeded",
			});
			// The code and bare message native reports for the same refusal.
			throw new WebTransportError(E_QUEUE_FULL, E_QUEUE_FULL);
		}
		// A server send made while others wait goes behind them, as on native.
		const behind = this.mgr.isServer && this.mgr.datagramWaiters.has(this);
		if (!behind && this._trySendDatagram(data)) return;
		// As on native: a server send waits for the byte budget, a client send
		// fails at once.
		if (!this.mgr.isServer)
			throw new WebTransportError(E_QUEUE_FULL, E_QUEUE_FULL);
		// The caller may reuse its buffer once this call yields.
		return this.mgr.datagramWaiters.await(this, data.slice());
	}

	/**
	 * @internal Send `data` now. False when the queued-byte budget cannot fit
	 * it; any other refusal throws.
	 */
	_trySendDatagram(data: Uint8Array): boolean {
		if (!this.mgr.endpoint.sendDatagram(this.conn, this.sessionId, data)) {
			const detail = this.mgr.endpoint.takeDatagramSendError();
			if (detail.startsWith(DATAGRAM_BUDGET_FULL)) return false;
			throw mapDatagramSendError(this.mgr, this.conn, this.sessionId, detail);
		}
		this.datagramsOutCount += 1;
		this.mgr._recordDatagramOut();
		return true;
	}

	/**
	 * Ask the peer to stop starting new streams and datagrams on this session
	 * (WT_DRAIN_SESSION): a graceful-shutdown signal that leaves in-flight work
	 * running. Returns false when the session is not established.
	 */
	drain(): boolean {
		if (this.isClosingOrClosed) return false;
		return this.mgr.drainSession(this);
	}

	/**
	 * Close this WebTransport session. The peer is told over a WT_CLOSE_SESSION
	 * capsule on the CONNECT stream; the QUIC connection stays up for any other
	 * sessions on it.
	 */
	close(info?: WtCloseInfo): void {
		validateCloseInfo(info);
		if (this.isClosed || this.closeRequested) return;
		this.closeRequested = true;
		// A local close starts the closing phase, which is what `draining`
		// reports; a peer that never drains must not leave it pending.
		this.resolveDraining();
		// The reason travels to the peer, but the close event that resolves
		// `closed` carries only a wasm-side error detail — empty for a clean
		// local close. Keep the caller's info so our own `closed` reports what
		// was asked for, matching native.
		this.localCloseInfo = info ?? {};
		this.mgr._rejectDatagramWaiters(this);
		this.mgr.closeSession(this, info);
	}

	private assertOpen(operation: string): void {
		if (!this.isClosed && !this.closeRequested) return;
		throw new WebTransportError(
			E_SESSION_CLOSED,
			`${E_SESSION_CLOSED}: cannot ${operation} after session close`,
		);
	}

	onDatagram(
		cb: (data: Uint8Array, reservation?: WasmPayloadReservation) => void,
		options: ReservationDeliveryOptions = {},
	): void {
		this.inbound.onDatagram(cb, options);
	}

	/**
	 * @internal Count one inbound datagram dropped above the session (for
	 * example by the W3C facade's bounded queue) in the manager's
	 * `datagramsDropped`. Internal-stability: not part of the public contract.
	 */
	recordDatagramDropped(): void {
		this.datagramsDroppedCount += 1;
		this.mgr._recordDatagramDropped();
	}

	metricsSnapshot(): SessionMetricsSnapshot {
		return {
			datagramsIn: this.datagramsInCount,
			datagramsOut: this.datagramsOutCount,
			streamsActive: this.mgr._activeStreamCount(this.conn, this.sessionId),
			// Retained bytes, not cumulative traffic: use the same reservation
			// accounting the governor charges limits against.
			queuedBytes: this.mgr._sessionQueuedBytes(this.conn, this.sessionId),
		};
	}

	/** Takes no options: any key is `E_INVALID_ARGUMENT`. */
	createBidirectionalStream(options?: Record<string, never>): WasmStream {
		assertKnownKeys(options, []);
		this.assertOpen("create a bidirectional stream");
		return this.mgr.openStream(this, true);
	}
	/** Takes no options: any key is `E_INVALID_ARGUMENT`. */
	createUnidirectionalStream(options?: Record<string, never>): WasmStream {
		assertKnownKeys(options, []);
		this.assertOpen("create a unidirectional stream");
		return this.mgr.openStream(this, false);
	}

	/**
	 * @internal Open again after a refused open, for a caller waiting for a
	 * slot (`waitUntilAvailable`): the first refusal counted in
	 * `limitExceededCount`, a retry's does not.
	 */
	_retryStreamOpen(bidi: boolean): WasmStream {
		this.assertOpen(
			bidi ? "create a bidirectional stream" : "create a unidirectional stream",
		);
		return this.mgr.openStream(this, bidi, true);
	}
	onIncomingStream(cb: (stream: WasmStream) => void): void {
		this.inbound.onIncomingStream(cb);
	}

	/** @internal */
	_markEstablished(): void {
		if (!this.established) {
			this.established = true;
			this.resolveReady();
		}
	}
	/** @internal The peer sent WT_DRAIN_SESSION. */
	_markDraining(): void {
		this.resolveDraining();
	}
	/** @internal */
	_markClosed(info: WtCloseInfo, errorDetail = ""): void {
		if (!this.isClosed) {
			this.isClosed = true;
			// A session that closed without ever draining still leaves the
			// closing phase behind it; never leave `draining` pending.
			this.resolveDraining();
			this.mgr._rejectDatagramWaiters(this);
			this._dropRetained();
			if (!this.established) {
				const error = wasmOperationError(
					errorDetail ||
						`${E_SESSION_CLOSED}: connection closed before session established (code ${info.code ?? 0})`,
					E_SESSION_CLOSED,
					"connection closed before session established",
				);
				this.rejectReady(error);
				this.rejectClosed(error);
				return;
			}
			// What was asked for locally wins; an absent code or reason reads
			// 0 and "", as on native.
			this.resolveClosed(
				normalizeCloseInfo(this.localCloseInfo ?? undefined, info),
			);
		}
	}
	/** @internal */
	_pushDatagram(
		data: Uint8Array,
		reservation?: WasmPayloadReservation,
	): boolean {
		this.datagramsInCount += 1;
		this.mgr._recordDatagramIn();
		return this.inbound.pushDatagram({ data, reservation });
	}
	/** @internal */
	_pushIncomingStream(stream: WasmStream): void {
		this.inbound.pushIncomingStream(stream);
	}

	/** @internal Release payloads/streams never handed to an application. */
	_dropRetained(): void {
		this.inbound.dropRetained();
	}
}
