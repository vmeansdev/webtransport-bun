import { toUint8Array } from "../../shared/buffer-source.js";
import { checkStreamErrorCode } from "../../shared/errors.js";
import { StreamActivity } from "../../shared/stream-idle.js";
import type { WasmTransportManager } from "../manager/manager.js";
import {
	accountedReservationBytes,
	deliverQueued,
	type ReservationDeliveryOptions,
	type RetainedStreamPayload,
	type WasmPayloadReservation,
} from "../manager/reservations.js";
import type { WasmSession } from "./session.js";
import { SendHalf } from "./stream-send-half.js";
import { StreamSignals } from "./stream-signals.js";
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
	private dataCbWrapped = false;
	/** @internal When the application last used this stream (`streamsIdle`). */
	readonly _activity = new StreamActivity();
	private readonly signals = new StreamSignals();
	/** Set once the session ended: reads and writes fail with E_SESSION_CLOSED. */
	private sessionEnded = false;
	private buffered: RetainedStreamPayload[] = [];
	private bufferedBytes = 0;
	// Per-half completion, mirroring the Rust core. The manager releases this
	// handle only when BOTH halves are done, so a bidi stream that FINs its
	// recv half can still deliver a later STOP_SENDING on its live send half.
	private recvDone: boolean;
	private readonly send: SendHalf;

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
		this.send = new SendHalf(!bidi && incoming);
	}

	write(data: Uint8Array): number {
		this._activity.touch();
		return this.mgr.endpoint.streamWrite(this.handle, toUint8Array(data));
	}
	/**
	 * Write ALL bytes, waiting out closed flow-control windows; unlike
	 * {@link write} this never silently drops a tail. A failed write ends the
	 * stream as on native: the send half is reset (the peer's code after its
	 * STOP_SENDING, else 0) and later writes fail with the same error. A
	 * refused chunk, or a write after finish() or the session ended, sends
	 * nothing.
	 */
	async writeAll(source: Uint8Array): Promise<void> {
		const ended = () => this._isSessionEnded();
		const run = () =>
			writeAllToWasmStream(
				this.mgr,
				this.conn,
				source,
				(chunk) => this.write(chunk),
				() => this.signals.stopCode,
				ended,
				this.session,
			);
		await this.send.write(ended, run, (code) => this.reset(code));
	}

	pause(): void {
		this.mgr.endpoint.streamPause(this.handle);
	}
	/** Resume inbound delivery after {@link pause}. */
	resume(): void {
		this.mgr.endpoint.streamResume(this.handle);
	}
	/**
	 * FIN the send half after any writeAll() still running, whose failure it
	 * rejects with. Resolves once the peer acknowledged the FIN, as on native;
	 * rejects with `E_STOP_SENDING`, `E_STREAM_RESET` or `E_SESSION_CLOSED` if
	 * the peer stops the half, it is reset, or the session ends first. A
	 * second call returns the same promise, which always carries a handler.
	 */
	finish(): Promise<void> {
		this._activity.touch();
		return this.send.finish(this._isSessionEnded(), () =>
			this.mgr.endpoint.streamFinish(this.handle),
		);
	}
	/** Throws `E_INVALID_ARGUMENT`, changing nothing, unless `code` is an integer in `0..2^32-1`. */
	reset(code: number): void {
		this._activity.touch();
		this.mgr.endpoint.streamReset(this.handle, checkStreamErrorCode(code));
		this.send.reset();
		this._maybeRelease();
	}
	/**
	 * STOP_SENDING on the recv half (cancel an incoming readable). Throws
	 * `E_INVALID_ARGUMENT`, changing nothing, unless `code` is an integer in
	 * `0..2^32-1`.
	 */
	stop(code: number): void {
		this._activity.touch();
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
		this.dataCbWrapped = options.wrapped === true;
		if (!this.dataCbWrapped) this._activity.touch();
		const buffered = this.buffered;
		this.buffered = [];
		this.bufferedBytes = 0;
		deliverQueued(buffered, (item) => this._deliverData(item));
	}
	/** Peer RESET_STREAM; replayed for a consumer that subscribes late. */
	onReset(cb: (code: number) => void): void {
		this.signals.onReset(cb);
	}
	/** Peer STOP_SENDING on our send half; reads continue, writes will fail. */
	onStopped(cb: (code: number) => void): void {
		this.signals.onStopped(cb);
	}
	/**
	 * @internal The session ended while the recv half was live: the read side
	 * fails with E_SESSION_CLOSED. Replayed for a late subscriber, like onReset.
	 */
	onSessionEnded(cb: () => void): void {
		this.signals.onSessionEnded(cb);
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
		this.signals.reset(0);
		this._maybeRelease();
	}
	/** @internal */
	_pushReset(code: number): void {
		this._dropRetained();
		// Park for a late subscriber like every other reset path — a peer reset
		// arriving before onReset must error the eventual consumer, not vanish.
		this.signals.reset(code);
		// A reset ends the recv half. On connection teardown the manager also
		// force-releases, so mark the send half done too to guarantee release.
		this.recvDone = true;
		this._maybeRelease();
	}
	/** @internal */
	_pushStopped(code: number): void {
		this.signals.stopped(code);
		this.send.stopped(code);
		this._maybeRelease();
	}
	/** @internal The peer acknowledged the FIN: finish() resolves. */
	_pushFinished(): void {
		this.send.acked();
		this._maybeRelease();
	}
	/**
	 * @internal Called when the stream's session (or its connection) ends.
	 * Ends a still-live recv half with E_SESSION_CLOSED, as native does (a
	 * cleanly-FINed stream is already settled), makes later writes fail the
	 * same way, then releases.
	 */
	_closeFromConnection(): void {
		this.sessionEnded = true;
		this.send.sessionEnded();
		this.mgr._releaseStream(this.handle);
		this._dropRetained();
		if (!this.recvDone) {
			this.recvDone = true;
			// Same parking rule as _pushReset: a consumer subscribing after the
			// session ended must still observe the failure.
			this.signals.sessionEnded();
		}
	}

	// Completed halves can leave the manager before the session-end sweep.
	private _isSessionEnded(): boolean {
		return this.sessionEnded || this.session?._ended === true;
	}

	/** @internal Check for shutdown even after a pre-pull FIN released the handle. */
	get _sessionEndedBeforeTakeover(): boolean {
		return this._isSessionEnded();
	}

	/** @internal Release from the manager's map once both halves are done. */
	private _maybeRelease(): void {
		if (this.recvDone && this.send.done) this.mgr._releaseStream(this.handle);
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
	// (Rust reuses freed token ids; see wasm/endpoint/endpoint.ts dispatchDecodedWasmEvent.)
	private _deliverData(item: RetainedStreamPayload): void {
		const callback = this.dataCb;
		if (!callback) return;
		if (!this.dataCbWrapped) this._activity.touch();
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
