import { Duplex, type DuplexOptions } from "node:stream";
import type { NativeReadableOwner } from "../native-readable.js";
import { createIncomingReadable } from "../read-group.js";
import {
	openReadSinkOnNativeHandle,
	type StreamSinkHandle,
	type StreamSinkOptions,
} from "../sink.js";
import { readStreamChunk } from "../stream-chunk-batch.js";
import {
	DEFAULT_STRICT_STREAM_ERRORS,
	type DirectReadable,
	type DirectReadMapping,
	finishNativeSendHandle,
	normalizeError,
	type Resettable,
	type StopSendable,
	type StreamHandleId,
	SUPPRESS_UNHANDLED_STREAM_ERROR_LOGS,
	streamError,
	teardownNativeBidiHandle,
	WT_DIRECT_READ_OWNER,
	WT_RESET,
	WT_STOP_SENDING,
} from "./stream-common.js";

export interface BidiStreamOptions extends DuplexOptions {
	handleId: StreamHandleId;
	nativeHandle?: any;
	strictStreamErrors?: boolean;
}

export class BidiStream extends Duplex implements Resettable, StopSendable {
	private readonly _handleId: StreamHandleId;
	#nativeHandle: any;
	#destroyed = false;
	#readableEnded = false;
	#writableFinished = false;
	#nativeTerminationRequested = false;
	/** The write or finish failure that ended the send half, if any. */
	#sendError: Error | null = null;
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
		this._handleId = opts.handleId;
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
	 * their callbacks never run. The receive half goes too, because the
	 * native bidi reset ends both directions of the stream.
	 */
	#failSend(err: Error): void {
		if (this.#sendError || this.#destroyed) return;
		this.#sendError = err;
		this.destroy(err);
	}

	/**
	 * Hand the receive half to a direct web readable. EOF frees the handle
	 * once the writable has finished too; a failed read destroys the stream
	 * and so aborts both halves (a read error is not re-emitted as a Node
	 * "error" event: the web stream carries it, as the async iterator's
	 * listener used to absorb it). A cancel sends STOP_SENDING and, unless the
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
			current: () => (this.#destroyed ? null : this.#nativeHandle),
			onRead: () => {
				this.#directReadStarted = true;
			},
			onEnd: () => this.#markReadableEnded(),
			onError: (err) => {
				const mapped = mapping.toError(err);
				this.destroy();
				return mapped;
			},
			onCancel: (reason) => {
				this[WT_STOP_SENDING](mapping.cancelCode(reason));
				if (mapping.destroyOnCancel) {
					if (!this.destroyed) this.destroy();
					return;
				}
				this.#markReadableEnded();
			},
		};
	}

	// -- Node stream overrides -----------------------

	override _read(_size: number): void {
		// The web readable owns the receive half; the Node side stays silent
		// rather than pushing an EOF that would free the handle under it.
		if (this.#directRead) return;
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
				// Never-reject sentinel: a string result IS an error code
				// (see unwrapNativeValue) — never deliverable as payload.
				if (typeof buf === "string") {
					this.destroy(streamError(buf));
					return;
				}
				if (buf && !this.#destroyed) this.push(buf);
				else this.push(null);
			})
			.catch((err: unknown) => this.destroy(streamError(err)));
	}

	override _write(
		chunk: Buffer,
		_encoding: BufferEncoding,
		callback: (error?: Error | null) => void,
	): void {
		const h = this.#nativeHandle;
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

	[WT_RESET](code?: number): void {
		this.#nativeTerminationRequested = true;
		const resetCode = code ?? 0;
		// Reset aborts the writable half. Stop the readable half as well so a
		// pending native read bridge cannot retain the N-API handle after reset.
		this.#nativeHandle?.stopSending?.(resetCode);
		this.#nativeHandle?.reset(resetCode);
		this.destroy();
	}

	[WT_STOP_SENDING](code?: number): void {
		this.#nativeHandle?.stopSending(code ?? 0);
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

// ---------------------------------------------------------------------------
// Outgoing uni stream (Writable)
// ---------------------------------------------------------------------------
