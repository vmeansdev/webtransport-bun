import { Duplex, type DuplexOptions } from "node:stream";
import { checkStreamErrorCode, sendResetCode } from "../../shared/errors.js";
import type { NativeReadableOwner } from "../recv/native-readable.js";
import type { StreamSinkHandle, StreamSinkOptions } from "../../sink/sink.js";
import { StreamActivity } from "../../shared/stream-idle.js";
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

	constructor(opts: BidiStreamOptions) {
		super({
			...opts,
			allowHalfOpen: true,
			// autoDestroy stays false: it interferes with the separately-exposed
			// Web Readable/Writable lifecycle. Instead we free the native handle
			// explicitly once BOTH halves complete (see the end/finish listeners
			// below) — previously the handle was stranded until GC on a bidi
			// stream that completed cleanly.
			autoDestroy: false,
			readableHighWaterMark: opts.readableHighWaterMark ?? 256 * 1024,
			writableHighWaterMark: opts.writableHighWaterMark ?? 256 * 1024,
		});
		this.#nativeHandle = opts.nativeHandle;
		this.#strictStreamErrors =
			opts.strictStreamErrors ?? DEFAULT_STRICT_STREAM_ERRORS;
		// Free the native handle when the stream completes cleanly: with
		// autoDestroy:false, a bidi stream whose readable reaches EOF and whose
		// writable finishes never runs _destroy() on its own, stranding the
		// native handle until GC. Destroy once BOTH halves are done (half-open
		// lifetimes are preserved because we wait for both events). A direct
		// web readable reports its EOF through the same path (see
		// WT_DIRECT_READ_OWNER), since Node's "end" never fires for it.
		this.once("end", () => this.#markReadableEnded());
		this.once("finish", () => {
			this.#writableFinished = true;
			this.#freeWhenBothDone();
		});
		reportUnhandledStreamErrors(this, "bidi stream", this.#strictStreamErrors);
	}

	#markReadableEnded(): void {
		this.#readableEnded = true;
		this.#freeWhenBothDone();
	}

	#freeWhenBothDone(): void {
		if (this.#readableEnded && this.#writableFinished && !this.#destroyed) {
			this.destroy();
		}
	}

	/**
	 * A failed write or finish terminates the stream: it is destroyed with the
	 * error, which resets the send half (echoing the peer's STOP_SENDING code
	 * when that is the failure) and later writes fail with the same error.
	 * With autoDestroy off Node only errors the writable, and later writes
	 * would buffer forever. The receive half goes too: a `Duplex` has one
	 * `destroy()`. Under a direct web readable (the W3C facade) only the send
	 * half is reset, and the readable keeps delivering. A failure that is the
	 * session's end ends the stream with it, with nothing on the wire.
	 */
	#failSend(err: Error): void {
		if (this.#sendError || this.#destroyed) return;
		this.#sendError = err;
		const withSession = endsWithSession(err);
		if (withSession) this[WT_SESSION_END]();
		if (!this.#direct) this.destroy(err);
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
					this.#destroyed || this.#sessionEnded ? null : this.#nativeHandle,
				sessionEnded: () => this.#sessionEnded,
				readStarted: () => {
					this.#directReadStarted = true;
				},
				readableEnded: () => this.#markReadableEnded(),
				readFailed: (err) => {
					this.#readError ??= err;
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

	// -- Node stream overrides -----------------------

	override _read(_size: number): void {
		this.#activity.touch();
		// The web readable owns the receive half; the Node side stays silent
		// rather than pushing an EOF that would free the handle under it.
		if (this.#direct) return;
		readNativeIntoNode(this, this.#nativeHandle, {
			sessionEnded: () => this.#sessionEnded,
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
		writeNodeChunk(this.#sendState(), chunk, callback, (err) =>
			this.#failSend(err),
		);
	}

	override _final(callback: (error?: Error | null) => void): void {
		this.#activity.touch();
		finishNodeWriter(this.#sendState(), callback, (err) => this.#failSend(err));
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
		if (!this.#destroyed) {
			this.#destroyed = true;
			// A pending native read() can keep the handle alive: abort both halves
			// unless both completed cleanly. Once the session ended (or a read or
			// write found it ending), it disposes the handle after the close.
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

	// -- Stream control extensions -------------------------------------------

	[WT_WRITE_ERROR](): Error | null {
		if (this.#sessionEnded) return sessionClosedError();
		return this.#sendError ?? this.#readError;
	}

	/**
	 * The session ended: stop using the native handle. A direct web readable
	 * errors with E_SESSION_CLOSED; a Node reader gets it on its next read,
	 * or now when bytes are already buffered for it, so none of them is
	 * delivered after the session ended. Nothing goes on the wire: the
	 * session's close ends the stream there, and a FIN or reset sent now
	 * could reach the peer ahead of it. The handle is released with the
	 * stream, without STOP_SENDING or RESET_STREAM.
	 */
	[WT_SESSION_END](): void {
		if (this.#sessionEnded) return;
		if (this.#readableEnded && this.#writableFinished) return;
		this.#sessionEnded = true;
		this.#nativeTerminationRequested = true;
		this.#direct?.released?.();
		if (!this.#destroyed && !this.#direct && this.readableLength > 0) {
			this.destroy(sessionClosedError());
		}
	}

	/**
	 * Tear the whole stream down: STOP_SENDING and RESET_STREAM with `code`,
	 * then destroy. A Node `Duplex` has one `destroy()`, so both halves go;
	 * `WT_ABORT_SEND` (a W3C `writable.abort()`) resets the sending half alone.
	 */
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
		this.#nativeHandle?.stopSending(stopCode);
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
