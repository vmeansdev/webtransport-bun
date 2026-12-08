import { toUint8Array } from "../buffer-source.js";
import { createMonotonicDeadline } from "../deadline.js";
import {
	E_BACKPRESSURE_TIMEOUT,
	E_LIMIT_EXCEEDED,
	E_SESSION_CLOSED,
	WebTransportError,
} from "../errors.js";
import type { WtCloseInfo } from "../shared.js";
import type { WasmTransportManager } from "./manager.js";
import {
	PENDING_SESSION_ID,
	type RetainedPayload,
	type WasmPayloadReservation,
} from "./reservations.js";
import type { WasmSession } from "./session.js";
import type { WasmStream } from "./stream.js";

export class WasmSessionBase {
	/** Resolves once established; REJECTS if the connection fails first. */
	readonly ready: Promise<void>;
	/** Resolves with close info after establishment, rejects if connect fails. */
	readonly closed: Promise<WtCloseInfo>;
	/**
	 * Resolves when the peer sends WT_DRAIN_SESSION, or when this side starts
	 * closing. Draining is advisory: the session keeps working until it closes.
	 */
	readonly draining: Promise<void>;
	protected resolveReady!: () => void;
	protected rejectReady!: (err: Error) => void;
	protected resolveClosed!: (info: WtCloseInfo) => void;
	protected resolveDraining!: () => void;
	protected rejectClosed!: (err: Error) => void;
	protected isClosed = false;
	protected closeRequested = false;
	protected localCloseInfo: WtCloseInfo | null = null;
	protected established = false;
	protected datagramCb:
		| ((data: Uint8Array, reservation?: WasmPayloadReservation) => void)
		| null = null;
	protected datagramCbRetainsReservation = false;
	protected datagramQueue: RetainedPayload[] = [];
	protected datagramQueuedBytes = 0;
	protected incomingCb: ((stream: WasmStream) => void) | null = null;
	protected incomingQueue: WasmStream[] = [];
	protected datagramsInCount = 0;
	protected datagramsOutCount = 0;

	constructor(
		protected mgr: WasmTransportManager,
		readonly conn: number,
		protected _sessionId: bigint,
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
	}

	get sessionId(): bigint {
		return this._sessionId;
	}

	/** Endpoint backpressure timeout used by waitUntilAvailable stream opens. */
	get backpressureTimeoutMs(): number {
		return this.mgr.options.limits.backpressureTimeoutMs;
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

	/** Quinn connection stats for W3C getStats(). */
	connectionStats(): {
		bytesSent: number;
		bytesReceived: number;
		packetsSent: number;
		packetsReceived: number;
		datagrams: {
			droppedIncoming: number;
			expiredIncoming: number;
			expiredOutgoing: number;
			lostOutgoing: number;
		};
	} {
		const stats = this.mgr.endpoint.connStats(this.conn);
		if (!stats || stats.error) {
			return {
				bytesSent: 0,
				bytesReceived: 0,
				packetsSent: 0,
				packetsReceived: 0,
				datagrams: {
					droppedIncoming: 0,
					expiredIncoming: 0,
					expiredOutgoing: 0,
					lostOutgoing: 0,
				},
			};
		}
		return {
			bytesSent: stats.bytesSent,
			bytesReceived: stats.bytesReceived,
			packetsSent: stats.packetsSent,
			packetsReceived: stats.packetsReceived,
			datagrams: stats.datagrams,
		};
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
		return this.mgr._effectiveMaxDatagramSize(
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
			throw new WebTransportError(
				E_LIMIT_EXCEEDED,
				`${E_LIMIT_EXCEEDED}: maxDatagramSize exceeded`,
			);
		}
		if (!this.mgr.endpoint.sendDatagram(this.conn, this.sessionId, data)) {
			throw this.mgr._datagramSendError(this.conn, this.sessionId);
		}
		this.datagramsOutCount += 1;
		this.mgr._recordDatagramOut();
	}

	/**
	 * Ask the peer to stop starting new streams and datagrams on this session
	 * (WT_DRAIN_SESSION): a graceful-shutdown signal that leaves in-flight work
	 * running. Returns false when the session is not established.
	 */
	drain(): boolean {
		if (this.isClosingOrClosed) return false;
		return this.mgr.drainSession(this as unknown as WasmSession);
	}

	/**
	 * Close this WebTransport session. The peer is told over a WT_CLOSE_SESSION
	 * capsule on the CONNECT stream; the QUIC connection stays up for any other
	 * sessions on it.
	 */
	close(info?: WtCloseInfo): void {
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
		this.mgr.closeSession(this as unknown as WasmSession, info);
	}
	protected assertOpen(operation: string): void {
		if (!this.isClosed && !this.closeRequested) return;
		throw new WebTransportError(
			E_SESSION_CLOSED,
			`${E_SESSION_CLOSED}: cannot ${operation} after session close`,
		);
	}
}
