import { Readable, type ReadableOptions } from "node:stream";
import { checkStreamErrorCode, teardownStreamErrorCode } from "../errors.js";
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
	normalizeError,
	type SessionEndable,
	type StopSendable,
	type StreamHandleId,
	SUPPRESS_UNHANDLED_STREAM_ERROR_LOGS,
	sessionClosedError,
	streamError,
	WT_DIRECT_READ_OWNER,
	WT_SESSION_END,
	WT_STOP_SENDING,
} from "./stream-common.js";

export interface RecvStreamOptions extends ReadableOptions {
	handleId: StreamHandleId;
	/** The addon's stream handle; opaque, set only by this package. */
	nativeHandle?: unknown;
	strictStreamErrors?: boolean;
}

export class RecvStream
	extends Readable
	implements StopSendable, SessionEndable
{
	#nativeHandle: any;
	#destroyed = false;
	#sessionEnded = false;
	#directRead = false;
	/** A direct web readable began reading the handle (sink exclusivity). */
	#directReadStarted = false;
	#strictStreamErrors = DEFAULT_STRICT_STREAM_ERRORS;

	constructor(opts: RecvStreamOptions) {
		super({
			...opts,
			autoDestroy: true,
			highWaterMark: opts.highWaterMark ?? 256 * 1024,
		});
		this.#nativeHandle = opts.nativeHandle;
		this.#strictStreamErrors =
			opts.strictStreamErrors ?? DEFAULT_STRICT_STREAM_ERRORS;
		this.on("error", (err) => {
			if (this.listenerCount("error") > 1) return;
			const e = normalizeError(err);
			if (!SUPPRESS_UNHANDLED_STREAM_ERROR_LOGS) {
				console.warn(
					`[webtransport] unhandled unidirectional recv stream error: ${e.message}`,
				);
			}
			if (this.#strictStreamErrors)
				queueMicrotask(() => {
					throw e;
				});
		});
	}

	/**
	 * Hand the stream to a direct web readable. EOF destroys cleanly (what
	 * autoDestroy did after "end"); a failed read sends STOP_SENDING(0) and
	 * destroys (what `destroy(err)` did, without a Node "error" event the web
	 * stream already carries); a cancel stops sending with the reason's code
	 * and destroys.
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
			onEnd: () => {
				if (!this.destroyed) this.destroy();
			},
			onError: (err) => {
				const mapped = mapping.toError(err);
				try {
					this.#nativeHandle?.stopSending?.(0);
				} catch {
					// Session teardown may already have closed the native stream.
				}
				if (!this.destroyed) this.destroy();
				return mapped;
			},
			onCancel: (reason) => {
				const { code, error } = teardownStreamErrorCode(reason);
				this[WT_STOP_SENDING](code);
				if (!this.destroyed) this.destroy();
				if (error) throw error;
			},
		};
	}

	override _read(_size: number): void {
		// The web readable owns the stream; see BidiStream._read.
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

	/** See BidiStream's WT_SESSION_END: same rule for the receive half alone. */
	[WT_SESSION_END](): void {
		if (this.#sessionEnded || this.#destroyed || this.readableEnded) return;
		this.#sessionEnded = true;
		if (!this.#directRead && this.readableLength > 0) {
			this.destroy(sessionClosedError());
		}
	}

	override _destroy(
		error: Error | null,
		callback: (error?: Error | null) => void,
	): void {
		if (!this.#destroyed) {
			this.#destroyed = true;
			const nativeHandle = this.#nativeHandle;
			if (error && !this.#sessionEnded) {
				try {
					nativeHandle?.stopSending?.(0);
				} catch (err) {
					const msg = err instanceof Error ? err.message : String(err);
					console.warn(
						`[webtransport] unidirectional recv stream stopSending on destroy failed: ${msg}`,
					);
				}
			}
			try {
				nativeHandle?.dispose?.();
			} catch {
				// Resource disposal is best-effort during stream teardown.
			}
			this.#nativeHandle = null;
		}
		callback(error);
	}

	[WT_STOP_SENDING](code?: number): void {
		const stopCode = checkStreamErrorCode(code);
		this.#nativeHandle?.stopSending(stopCode);
	}

	/**
	 * Hand this stream to a native sink (RFC_STREAM_SINK): a native task
	 * drains it into the returned SharedArrayBuffer ring for a Worker-side
	 * SinkReader, off the JS event loop. One-way: facade reads error with
	 * E_SINK_ACTIVE afterwards. Throws E_SINK_READ_ACTIVE once facade
	 * reading started.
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
