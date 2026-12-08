import { toUint8Array } from "../buffer-source.js";
import { checkStreamErrorCode } from "../errors.js";
import type { WasmTransportManager } from "./manager.js";
import { sessionEndedError } from "./options-defaults.js";
import {
	accountedReservationBytes,
	type ReservationDeliveryOptions,
	type RetainedStreamPayload,
	type WasmPayloadReservation,
} from "./reservations.js";
import type { WasmSession } from "./session.js";
import { writeAllToWasmStream } from "./stream-write.js";

export class WasmStream {
	private dataCb:
		| ((
				data: Uint8Array,
				fin: boolean,
				reservation?: WasmPayloadReservation,
		  ) => void)
		| null = null;
	private dataCbRetainsReservation = false;
	private resetCb: ((code: number) => void) | null = null;
	/** Reset surfaced before a consumer subscribed; replayed by onReset. */
	private pendingResetCode: number | null = null;
	private stoppedCb: ((code: number) => void) | null = null;
	private sessionEndedCb: (() => void) | null = null;
	/** The session ended under a live recv half before anyone subscribed. */
	private sessionEndPending = false;
	/** Set once the session ended: reads and writes fail with E_SESSION_CLOSED. */
	private sessionEnded = false;
	private buffered: RetainedStreamPayload[] = [];
	private bufferedBytes = 0;
	/** Set when the peer STOP_SENDINGs our send half: writes will fail. */
	private stopCode: number | null = null;
	// Per-half completion, mirroring the Rust core. The manager releases this
	// handle only when BOTH halves are done, so a bidi stream that FINs its
	// recv half can still deliver a later STOP_SENDING on its live send half.
	private recvDone: boolean;
	private sendDone: boolean;

	/** @experimental Wasm engine internals; may change in a 1.x minor (docs/SPEC.md, "Experimental surfaces"). */
	constructor(
		private mgr: WasmTransportManager,
		/** @experimental Wasm engine internals; may change in a 1.x minor (docs/SPEC.md, "Experimental surfaces"). */
		readonly conn: number,
		/** @experimental Wasm engine internals; may change in a 1.x minor (docs/SPEC.md, "Experimental surfaces"). */
		readonly handle: number,
		readonly bidi: boolean,
		/** True for a peer-opened stream (via onStreamOpened). */
		incoming = false,
		private session: WasmSession | null = null,
	) {
		// Uni streams have only one half live: a peer-opened uni is recv-only
		// (no send half), a self-opened uni is send-only (no recv half).
		this.recvDone = !bidi && !incoming;
		this.sendDone = !bidi && incoming;
	}

	write(data: Uint8Array): number {
		return this.mgr.endpoint.streamWrite(this.handle, toUint8Array(data));
	}
	/**
	 * Write ALL bytes, waiting out closed flow-control windows. Unlike
	 * {@link write} (which returns the count accepted and may take less than
	 * the full chunk), this never silently drops a tail. Rejects if the stream
	 * is closed or reset mid-write.
	 */
	async writeAll(source: Uint8Array): Promise<void> {
		return writeAllToWasmStream(
			this.mgr,
			this.conn,
			source,
			(chunk) => this.write(chunk),
			() => this.stopCode,
			() => this._isSessionEnded(),
		);
	}

	pause(): void {
		this.mgr.endpoint.streamPause(this.handle);
	}
	/** Resume inbound delivery after {@link pause}. */
	resume(): void {
		this.mgr.endpoint.streamResume(this.handle);
	}
	/** Throws `E_SESSION_CLOSED`, sending nothing, once the stream's session ended. */
	finish(): void {
		if (this._isSessionEnded()) throw sessionEndedError();
		this.mgr.endpoint.streamFinish(this.handle);
		this.sendDone = true;
		this._maybeRelease();
	}
	/** Throws `E_INVALID_ARGUMENT`, changing nothing, unless `code` is an integer in `0..2^32-1`. */
	reset(code: number): void {
		this.mgr.endpoint.streamReset(this.handle, checkStreamErrorCode(code));
		this.sendDone = true;
		this._maybeRelease();
	}
	/**
	 * STOP_SENDING on the recv half (cancel an incoming readable). Throws
	 * `E_INVALID_ARGUMENT`, changing nothing, unless `code` is an integer in
	 * `0..2^32-1`.
	 */
	stop(code: number): void {
		this.mgr.endpoint.streamStop(this.handle, checkStreamErrorCode(code));
		this.recvDone = true;
		this._dropRetained();
		this._maybeRelease();
	}

	onData(
		cb: (
			data: Uint8Array,
			fin: boolean,
			reservation?: WasmPayloadReservation,
		) => void,
		options: ReservationDeliveryOptions = {},
	): void {
		this.dataCb = cb;
		this.dataCbRetainsReservation = options.retainReservation === true;
		const buffered = this.buffered;
		this.buffered = [];
		this.bufferedBytes = 0;
		for (let index = 0; index < buffered.length; index += 1) {
			const item = buffered[index];
			if (!item) continue;
			try {
				this._deliverData(item);
			} catch (error) {
				for (const pending of buffered.slice(index + 1)) {
					pending.reservation?.release();
				}
				throw error;
			}
		}
	}
	onReset(cb: (code: number) => void): void {
		this.resetCb = cb;
		// A reset surfaced before subscription (e.g. a recv-budget overflow on a
		// stream nobody was reading yet) must not strand a later consumer.
		if (this.pendingResetCode !== null) {
			const code = this.pendingResetCode;
			this.pendingResetCode = null;
			cb(code);
		}
	}
	/** Peer STOP_SENDING on our send half; reads continue, writes will fail. */
	onStopped(cb: (code: number) => void): void {
		this.stoppedCb = cb;
		if (this.stopCode !== null) cb(this.stopCode);
	}
	/**
	 * @internal The session ended while the recv half was live: the read side
	 * fails with E_SESSION_CLOSED. Replayed for a late subscriber, like onReset.
	 */
	onSessionEnded(cb: () => void): void {
		this.sessionEndedCb = cb;
		if (this.sessionEndPending) {
			this.sessionEndPending = false;
			cb();
		}
	}

	/** @internal */
	_pushData(
		data: Uint8Array,
		fin: boolean,
		reservation?: WasmPayloadReservation,
	): void {
		const retained = { data, fin, reservation };
		if (this.dataCb) {
			// A throwing consumer must not skip the fin bookkeeping: without it
			// the handle stays in mgr.streams until connection teardown.
			// (_deliverData already releases the reservation on the throw path.)
			try {
				this._deliverData(retained);
			} finally {
				if (fin) {
					this.recvDone = true;
					this._maybeRelease();
				}
			}
			return;
		}
		const nextBytes =
			this.bufferedBytes + accountedReservationBytes(data, reservation, fin);
		if (nextBytes > this.mgr.options.limits.maxQueuedBytesPerStream) {
			reservation?.release();
			this.mgr._reportResourceError(
				new Error("E_QUEUE_FULL: maxQueuedBytesPerStream reached"),
			);
			this._failInboundPressure();
			return;
		}
		this.buffered.push(retained);
		this.bufferedBytes = nextBytes;
		if (fin) {
			this.recvDone = true;
			this._maybeRelease();
		}
	}
	/**
	 * @internal Recv-budget failure (queue overflow or a failed host-reservation
	 * adoption): fail the recv half CLOSED instead of silently dropping payload
	 * bytes — if JS/Rust accounting ever drift, a live stream missing bytes is
	 * silent data corruption. STOP_SENDING tells the peer; the reset surfaced
	 * here (buffered chunks are still delivered first on a late onData
	 * subscribe) errors the consumer instead of hanging it until idle timeout.
	 */
	_failInboundPressure(): void {
		if (this.recvDone) return;
		this.mgr.endpoint.streamStop(this.handle, 0);
		this.recvDone = true;
		this._surfaceReset(0);
		this._maybeRelease();
	}
	/** Deliver a reset now, or park it for the eventual onReset subscriber. */
	private _surfaceReset(code: number): void {
		if (this.resetCb) this.resetCb(code);
		else this.pendingResetCode = code;
	}
	/** @internal */
	_pushReset(code: number): void {
		this._dropRetained();
		// Park for a late subscriber like every other reset path — a peer reset
		// arriving before onReset must error the eventual consumer, not vanish.
		this._surfaceReset(code);
		// A reset ends the recv half. On connection teardown the manager also
		// force-releases, so mark the send half done too to guarantee release.
		this.recvDone = true;
		this._maybeRelease();
	}
	/** @internal */
	_pushStopped(code: number): void {
		if (this.stopCode === null) {
			this.stopCode = code;
			this.stoppedCb?.(code);
		}
		this.sendDone = true;
		this._maybeRelease();
	}
	/**
	 * @internal Called when the stream's session (or its connection) ends.
	 * Ends a still-live recv half with E_SESSION_CLOSED, as native does (a
	 * cleanly-FINed stream is already settled), makes later writes fail the
	 * same way, then releases.
	 */
	_closeFromConnection(): void {
		this._dropRetained();
		this.sessionEnded = true;
		if (!this.recvDone) {
			this.recvDone = true;
			// Same parking rule as _pushReset: a consumer subscribing after the
			// session ended must still observe the failure.
			if (this.sessionEndedCb) this.sessionEndedCb();
			else this.sessionEndPending = true;
		}
		this.sendDone = true;
		this.mgr._releaseStream(this.handle);
	}

	/**
	 * Whether the stream's session ended. A stream whose halves both ended
	 * left the manager's map, so the session-end sweep never reaches it; its
	 * session still says so.
	 */
	private _isSessionEnded(): boolean {
		return this.sessionEnded || this.session?._ended === true;
	}

	/** @internal Release from the manager's map once both halves are done. */
	private _maybeRelease(): void {
		if (this.recvDone && this.sendDone) this.mgr._releaseStream(this.handle);
	}

	/** @internal Release every payload still retained before a consumer. */
	_dropRetained(): void {
		for (const item of this.buffered) item.reservation?.release();
		this.buffered = [];
		this.bufferedBytes = 0;
	}

	// INVARIANT (double-release safety): when a callback throws, the release
	// here runs first and the rethrow then reaches dispatchDecodedWasmEvent's
	// catch, which releases the same RAW token id again. That second release is
	// a safe no-op ONLY because both happen synchronously in the same dispatch
	// — no wt_poll_event (and thus no Rust-side token allocation) can interleave,
	// so the id cannot yet have been reused for a different live reservation.
	// (Rust reuses freed token ids; see backend-wasm.ts dispatchDecodedWasmEvent.)
	private _deliverData(item: RetainedStreamPayload): void {
		const callback = this.dataCb;
		if (!callback) return;
		if (this.dataCbRetainsReservation) {
			try {
				callback(item.data, item.fin, item.reservation);
			} catch (error) {
				item.reservation?.release();
				throw error;
			}
			return;
		}
		try {
			callback(item.data, item.fin);
		} finally {
			item.reservation?.release();
		}
	}
}
