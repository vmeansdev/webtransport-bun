import { Duplex, type DuplexOptions } from "node:stream";
import {
	checkStreamErrorCode,
	isPeerStreamReset,
	teardownStreamErrorCode,
} from "../errors.js";
import type { NativeReadableOwner } from "../native-readable.js";
import {
	openReadSinkOnNativeHandle,
	type StreamSinkHandle,
	type StreamSinkOptions,
} from "../sink.js";
import { readStreamChunk } from "../stream-chunk-batch.js";
import {
	DEFAULT_STRICT_STREAM_ERRORS,
	type DirectReadMapping,
	finishNativeSendHandle,
	normalizeError,
	type Resettable,
	type SendAbortable,
	type SessionEndable,
	type StopSendable,
	type StreamHandleId,
	SUPPRESS_UNHANDLED_STREAM_ERROR_LOGS,
	sendResetCode,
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
	#directRead = false;
	/** A direct web readable began reading the handle (sink exclusivity). */
	#directReadStarted = false;
	#strictStreamErrors = DEFAULT_STRICT_STREAM_ERRORS;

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
		this.on("error", (err) => {
			if (this.listenerCount("error") > 1) return;
			const e = normalizeError(err);
			if (!SUPPRESS_UNHANDLED_STREAM_ERROR_LOGS) {
				console.warn(
					`[webtransport] unhandled bidi stream error: ${e.message}`,
				);
			}
			if (this.#strictStreamErrors)
				queueMicrotask(() => {
					throw e;
				});
		});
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
	 * Node's own handling is insufficient here: with autoDestroy off it errors
	 * the writable without destroying it, so later writes buffer forever with
	 * their callbacks never run. The receive half goes too: a Node `Duplex`
	 * has one `destroy()`. Under a direct web readable (the W3C facade) only
	 * the send half is reset: the web writable is already errored, so Node's
	 * writable is never written again, and the readable keeps delivering.
	 */
	#failSend(err: Error): void {
		if (this.#sendError || this.#destroyed) return;
		this.#sendError = err;
		if (!this.#directRead) {
			this.destroy(err);
			return;
		}
		try {
			this.#nativeHandle?.reset?.(sendResetCode(err));
		} catch {
			// Session teardown may already have closed the native stream.
		}
		this.#writableFinished = true;
		this.#freeWhenBothDone();
	}

	/**
	 * Hand the receive half to a direct web readable. EOF frees the handle
	 * once the writable has finished too, and so does the peer's RESET_STREAM,
	 * which ends only the receive half (W3C); the writable stays usable. Any
	 * other failed read (the session ending) destroys the stream and so aborts
	 * both halves, and later writes fail with the read error (it
	 * is not re-emitted as a Node "error" event: the web stream carries it, as
	 * the async iterator's listener used to absorb it). A cancel sends
	 * STOP_SENDING and, unless the
	 * mapping asks for a full destroy, ends only the receive half: the handle
	 * is freed when the writable finishes. The Node adapter this replaces meant
	 * the same (`destroyOnReadableCancel = false`) but did not deliver it —
	 * its async iterator's `return()` destroyed the duplex anyway, so a
	 * cancelled readable took the writable with it.
	 */
	[WT_DIRECT_READ_OWNER](
		mapping: DirectReadMapping,
	): NativeReadableOwner | null {
		if (this.#directRead || !this.#nativeHandle || this.#destroyed) return null;
		this.#directRead = true;
		return {
			current: () =>
				this.#destroyed || this.#sessionEnded ? null : this.#nativeHandle,
			releasedError: () =>
				this.#sessionEnded ? mapping.toError(sessionClosedError()) : undefined,
			onRead: () => {
				this.#directReadStarted = true;
			},
			onEnd: () => this.#markReadableEnded(),
			onError: (err) => {
				const mapped = mapping.toError(err);
				if (isPeerStreamReset(err)) {
					this.#markReadableEnded();
					return mapped;
				}
				this.#readError ??= normalizeError(mapped);
				this.destroy();
				return mapped;
			},
			onCancel: (reason) => {
				const { code, error } = teardownStreamErrorCode(reason);
				this[WT_STOP_SENDING](code);
				if (mapping.destroyOnCancel) {
					if (!this.destroyed) this.destroy();
				} else {
					this.#markReadableEnded();
				}
				if (error) throw error;
			},
		};
	}

	// -- Node stream overrides -----------------------

	override _read(_size: number): void {
		// The web readable owns the receive half; the Node side stays silent
		// rather than pushing an EOF that would free the handle under it.
		if (this.#directRead) return;
		if (this.#sessionEnded) {
			this.destroy(sessionClosedError());
			return;
		}
		const h = this.#nativeHandle;
		if (!h || this.#destroyed) {
			this.push(null);
			return;
		}
		// One crossing, one push: batching enlarges the chunk and never turns a
		// single push into a loop, so `push() === false` still stops the reader
		// exactly where it did before.
		readStreamChunk(h)
			.then((buf: Uint8Array | string | null) => {
				if (this.#sessionEnded) {
					this.destroy(sessionClosedError());
					return;
				}
				// Never-reject sentinel: a string result IS an error code
				// (see unwrapNativeValue) — never deliverable as payload.
				if (typeof buf === "string") {
					this.destroy(streamError(buf));
					return;
				}
				if (buf && !this.#destroyed) this.push(buf);
				else this.push(null);
			})
			.catch((err: unknown) =>
				this.destroy(
					this.#sessionEnded ? sessionClosedError() : streamError(err),
				),
			);
	}

	override _write(
		chunk: Buffer,
		_encoding: BufferEncoding,
		callback: (error?: Error | null) => void,
	): void {
		const h = this.#nativeHandle;
		if (this.#sessionEnded) {
			callback(sessionClosedError());
			return;
		}
		if (this.#sendError) {
			callback(this.#sendError);
			return;
		}
		if (!h || this.#destroyed) {
			callback(streamError("E_STREAM_RESET"));
			return;
		}
		const fail = (reason: unknown): void => {
			const err = streamError(reason);
			this.#failSend(err);
			callback(err);
		};
		h.write(chunk)
			.then((code: string | null | undefined) =>
				typeof code === "string" ? fail(code) : callback(),
			)
			.catch(fail);
	}

	override _final(callback: (error?: Error | null) => void): void {
		if (this.#sessionEnded) {
			callback(sessionClosedError());
			return;
		}
		const h = this.#nativeHandle;
		if (!h || this.#destroyed) {
			callback();
			return;
		}
		const fail = (reason: unknown): void => {
			const err = streamError(reason);
			this.#failSend(err);
			callback(err);
		};
		finishNativeSendHandle(h, callback, fail);
	}

	override _destroy(
		error: Error | null,
		callback: (error?: Error | null) => void,
	): void {
		if (!this.#destroyed) {
			this.#destroyed = true;
			const nativeHandle = this.#nativeHandle;
			// A forced destroy can leave a pending native read() promise holding the
			// N-API handle alive. Abort both halves unless both Node halves completed
			// cleanly, so session teardown wakes that read and releases the native
			// stream object without adding a reset to a clean FIN/finish path.
			teardownNativeBidiHandle(
				nativeHandle,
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
		if (!this.#destroyed && !this.#directRead && this.readableLength > 0) {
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
		this.#nativeTerminationRequested = true;
		this.#nativeHandle?.stopSending?.(resetCode);
		this.#nativeHandle?.reset(resetCode);
		this.destroy();
	}

	[WT_ABORT_SEND](code: number): void {
		if (this.#destroyed || this.#writableFinished) return;
		this.#nativeHandle?.reset(code);
		this.#sendError ??= streamError("E_STREAM_RESET");
		this.#writableFinished = true;
		this.#freeWhenBothDone();
	}

	[WT_STOP_SENDING](code?: number): void {
		const stopCode = checkStreamErrorCode(code);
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
		const h = this.#nativeHandle;
		if (!h || this.#destroyed) throw streamError("E_STREAM_RESET");
		if (
			this.readableDidRead ||
			this.readableFlowing !== null ||
			this.#directReadStarted
		) {
			throw streamError("E_SINK_READ_ACTIVE");
		}
		return openReadSinkOnNativeHandle(h, opts);
	}
}
