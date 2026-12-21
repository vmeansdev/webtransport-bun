import { Duplex, type DuplexOptions } from "node:stream";
import { checkStreamErrorCode, sendResetCode } from "../../shared/errors.js";
import { endSessionWriters } from "../../shared/session-writable.js";
import { StreamActivity } from "../../shared/stream-idle.js";
import type { StreamSinkHandle, StreamSinkOptions } from "../../sink/sink.js";
import type { NativeReadableOwner } from "../recv/native-readable.js";
import { discardUnread } from "./discard-unread.js";
import { SessionEndDrain } from "./session-end-drain.js";
import { bidiDirectReadOwner } from "./stream-bidi-direct-read.js";
import {
	DEFAULT_STRICT_STREAM_ERRORS,
	type DirectReadMapping,
	endsWithSession,
	type Resettable,
	type SendAbortable,
	type SessionEndable,
	type StopSendable,
	type StreamHandleId,
	sessionClosedError,
	streamError,
	teardownNativeBidiHandle,
	type WriteErrorSource,
	WT_ABORT_SEND,
	WT_DIRECT_READ_OWNER,
	WT_ENDED_WITH_SESSION,
	WT_RESET,
	WT_SESSION_END,
	WT_STOP_SENDING,
	WT_WRITE_ERROR,
} from "./stream-common.js";
import {
	finishNodeWriter,
	type NodeSendState,
	openNodeReadSink,
	readNativeIntoNode,
	reportUnhandledStreamErrors,
	writeNodeChunk,
} from "./stream-io.js";

export interface BidiStreamOptions extends DuplexOptions {
	handleId: StreamHandleId;
	/** The addon's stream handle; opaque, set only by this package. */
	nativeHandle?: unknown;
	strictStreamErrors?: boolean;
}

export class BidiStream
	extends Duplex
	implements
		Resettable,
		StopSendable,
		SendAbortable,
		WriteErrorSource,
		SessionEndable
{
	#nativeHandle: any;
	#destroyed = false;
	#sessionEnded = false;
	#readableEnded = false;
	#writableFinished = false;
	#nativeTerminationRequested = false;
	/** The write or finish failure that ended the send half, if any. */
	#sendError: Error | null = null;
	/** The direct read failure that destroyed the stream, if any. */
	#readError: Error | null = null;
	/** The direct web readable's owner; released at session end. */
	#direct: NativeReadableOwner | null = null;
	/** A direct web readable began reading the handle (sink exclusivity). */
	#directReadStarted = false;
	#strictStreamErrors = DEFAULT_STRICT_STREAM_ERRORS;
	readonly #activity = new StreamActivity(this);
	readonly #drain = new SessionEndDrain();

	constructor(opts: BidiStreamOptions) {
		super({
			...opts,
			allowHalfOpen: true,
			// autoDestroy stays false: it interferes with the separately-exposed
			// Web Readable/Writable lifecycle (see the end/finish listeners).
			autoDestroy: false,
			readableHighWaterMark: opts.readableHighWaterMark ?? 256 * 1024,
			writableHighWaterMark: opts.writableHighWaterMark ?? 256 * 1024,
		});
		this.#nativeHandle = opts.nativeHandle;
		this.#strictStreamErrors =
			opts.strictStreamErrors ?? DEFAULT_STRICT_STREAM_ERRORS;
		// With autoDestroy off nothing runs _destroy() once both halves
		// completed cleanly, so the handle would wait for GC: destroy once BOTH
		// are done (half-open lifetimes are kept). A direct web readable
		// reports its EOF here too (WT_DIRECT_READ_OWNER); "end" never fires.
		this.once("end", () => this.#markReadableEnded());
		this.once("finish", () => {
			this.#writableFinished = true;
			this.#freeWhenBothDone();
		});
		reportUnhandledStreamErrors(this, "bidi stream", this.#strictStreamErrors);
	}

	#markReadableEnded(): void {
		this.#readableEnded = true;
		this.#drain.finish();
		this.#freeWhenBothDone();
	}

	#freeWhenBothDone(): void {
		if (this.#readableEnded && this.#writableFinished && !this.#destroyed) {
			this.destroy();
		}
	}

	/**
	 * A failed write or finish destroys the stream with the error (with
	 * autoDestroy off, later writes would otherwise buffer forever), resetting
	 * the send half with the peer's STOP_SENDING code when that is the failure.
	 * Under a direct web readable only the send half is reset. A failure that
	 * is the session's end ends the stream with it, with nothing on the wire.
	 */
	#failSend(err: Error): void {
		if (this.#sendError || this.#destroyed) return;
		this.#sendError = err;
		const withSession = endsWithSession(err);
		if (withSession) this[WT_SESSION_END]();
		if (!this.#direct) this.#drain.whenDrained(() => this.destroy(err));
		if (!this.#direct || withSession) return;
		try {
			this.#nativeHandle?.reset?.(sendResetCode(err));
		} catch {
			// Session teardown may already have closed the native stream.
		}
		this.#writableFinished = true;
		this.#freeWhenBothDone();
	}

	/** Hand the receive half to a direct web readable; see {@link bidiDirectReadOwner}. */
	[WT_DIRECT_READ_OWNER](
		mapping: DirectReadMapping,
	): NativeReadableOwner | null {
		if (this.#direct || !this.#nativeHandle || this.#destroyed) return null;
		this.#direct = bidiDirectReadOwner(
			{
				handle: () =>
					this.#destroyed || (this.#sessionEnded && !this.#drain.active)
						? null
						: this.#nativeHandle,
				sessionEnded: () => this.#sessionEnded,
				readStarted: () => {
					this.#directReadStarted = true;
				},
				readableEnded: () => this.#markReadableEnded(),
				readFailed: (err) => {
					this.#readError ??= err;
					this.#drain.finish();
				},
				endWithSession: () => this[WT_SESSION_END](),
				stopSending: (code) => this[WT_STOP_SENDING](code),
				destroyed: () => this.destroyed,
				destroy: () => this.destroy(),
			},
			mapping,
		);
		return this.#direct;
	}

	override _read(_size: number): void {
		this.#activity.touch();
		// The web readable or the drain owns the receive half.
		if (this.#direct || this.#drain.active) return;
		this.#drain.trackNodeRead(this.#readNode());
	}

	#readNode() {
		return readNativeIntoNode(this, this.#nativeHandle, {
			sessionEnded: () => this.#sessionEnded && !this.#drain.active,
			destroyed: () => this.#destroyed,
			endWithSession: () => this[WT_SESSION_END](),
		});
	}

	override _write(
		chunk: Buffer,
		_encoding: BufferEncoding,
		callback: (error?: Error | null) => void,
	): void {
		this.#activity.touch();
		const done = this.#drain.after(callback);
		writeNodeChunk(this.#sendState(), chunk, done, (e) => this.#failSend(e));
	}

	override _final(callback: (error?: Error | null) => void): void {
		this.#activity.touch();
		const done = this.#drain.after(callback);
		finishNodeWriter(this.#sendState(), done, (e) => this.#failSend(e));
	}

	#sendState(): NodeSendState {
		return {
			sessionEnded: this.#sessionEnded,
			sendError: this.#sendError,
			handle: this.#destroyed ? null : this.#nativeHandle,
		};
	}

	override _destroy(
		error: Error | null,
		callback: (error?: Error | null) => void,
	): void {
		this.#drain.finish();
		if (!this.#destroyed) {
			this.#destroyed = true;
			// Abort both halves unless both completed cleanly; once the session
			// ended, it disposes the handle after the close.
			if (!this.#sessionEnded)
				teardownNativeBidiHandle(
					this.#nativeHandle,
					!this.#nativeTerminationRequested &&
						Boolean(error || !this.#readableEnded || !this.#writableFinished),
					this.#sendError,
				);
			this.#nativeHandle = null;
		}
		callback(error);
	}
	[WT_WRITE_ERROR](): Error | null {
		if (this.#sessionEnded) return sessionClosedError();
		return this.#sendError ?? this.#readError;
	}

	/**
	 * The session ended. With a read waiting, the receive half reads on to its
	 * end first (SessionEndDrain; the promise settles then). Otherwise a
	 * direct web readable errors with E_SESSION_CLOSED, and a Node reader at
	 * its next read or now when bytes are buffered. Nothing goes on the wire.
	 * Called again (a failed write ended it first), it returns that drain.
	 */
	[WT_SESSION_END](): Promise<void> | undefined {
		if (this.#sessionEnded) return this.#drain.pending;
		if (this.#readableEnded && this.#writableFinished) return undefined;
		this.#sessionEnded = true;
		endSessionWriters(this);
		this.#nativeTerminationRequested = true;
		if (this.#direct)
			return this.#direct.released?.() ? this.#drain.start() : undefined;
		if (this.#destroyed) return undefined;
		const drained = this.#readableEnded
			? undefined
			: this.#drain.drainNode(() => this.#readNode());
		if (!drained && this.readableLength > 0) discardUnread(this);
		return drained;
	}
	[WT_ENDED_WITH_SESSION](): boolean {
		return this.#sessionEnded;
	}

	/** STOP_SENDING and RESET_STREAM with `code`, then destroy both halves;
	 * `WT_ABORT_SEND` (a W3C `writable.abort()`) resets the sending half alone. */
	[WT_RESET](code?: number): void {
		const resetCode = checkStreamErrorCode(code);
		this.#activity.touch();
		this.#nativeTerminationRequested = true;
		this.#nativeHandle?.stopSending?.(resetCode);
		this.#nativeHandle?.reset(resetCode);
		this.destroy();
	}

	[WT_ABORT_SEND](code: number): void {
		this.#activity.touch();
		if (this.#destroyed || this.#writableFinished) return;
		this.#nativeHandle?.reset(code);
		this.#sendError ??= streamError("E_STREAM_RESET");
		this.#writableFinished = true;
		this.#freeWhenBothDone();
	}

	[WT_STOP_SENDING](code?: number): void {
		const stopCode = checkStreamErrorCode(code);
		this.#activity.touch();
		if (!this.#sessionEnded) this.#nativeHandle?.stopSending(stopCode);
	}

	/**
	 * Hand this stream's readable half to a native sink (RFC_STREAM_SINK): a
	 * native task drains it into the returned SharedArrayBuffer ring for a
	 * Worker-side SinkReader, off the JS event loop. One-way: facade reads
	 * error with E_SINK_ACTIVE afterwards (which destroys this Duplex, both
	 * halves — finish writing before reading-side errors matter, or use a
	 * uni stream). Throws E_SINK_READ_ACTIVE once facade reading started.
	 *
	 * @experimental Native stream sink (RFC_STREAM_SINK); may change in a 1.x minor (docs/SPEC.md, "Experimental surfaces").
	 */
	openReadSink(opts?: StreamSinkOptions): StreamSinkHandle {
		this.#activity.touch();
		return openNodeReadSink(
			this,
			this.#nativeHandle,
			this.#destroyed,
			this.#directReadStarted,
			opts,
		);
	}
}
