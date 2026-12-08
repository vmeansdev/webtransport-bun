import { Writable, type WritableOptions } from "node:stream";
import { checkStreamErrorCode } from "../errors.js";
import {
	DEFAULT_STRICT_STREAM_ERRORS,
	type Resettable,
	type SessionEndable,
	type StreamHandleId,
	sendResetCode,
	sessionClosedError,
	streamError,
	type WriteErrorSource,
	WT_RESET,
	WT_SESSION_END,
	WT_WRITE_ERROR,
} from "./stream-common.js";
import {
	finishNativeWriter,
	reportUnhandledStreamErrors,
	writeNativeChunk,
} from "./stream-io.js";

export interface SendStreamOptions extends WritableOptions {
	handleId: StreamHandleId;
	/** The addon's stream handle; opaque, set only by this package. */
	nativeHandle?: unknown;
	strictStreamErrors?: boolean;
}

export class SendStream
	extends Writable
	implements Resettable, WriteErrorSource, SessionEndable
{
	#nativeHandle: any;
	#destroyed = false;
	#sessionEnded = false;
	/** The failure whose peer code the destroy-time reset echoes. */
	#sendError: Error | null = null;
	#strictStreamErrors = DEFAULT_STRICT_STREAM_ERRORS;

	constructor(opts: SendStreamOptions) {
		super({
			...opts,
			autoDestroy: true,
			highWaterMark: opts.highWaterMark ?? 256 * 1024,
		});
		this.#nativeHandle = opts.nativeHandle;
		this.#strictStreamErrors =
			opts.strictStreamErrors ?? DEFAULT_STRICT_STREAM_ERRORS;
		reportUnhandledStreamErrors(
			this,
			"unidirectional send stream",
			this.#strictStreamErrors,
		);
	}

	override _write(
		chunk: Buffer,
		_encoding: BufferEncoding,
		callback: (error?: Error | null) => void,
	): void {
		if (this.#sessionEnded) {
			callback(sessionClosedError());
			return;
		}
		const h = this.#nativeHandle;
		if (!h || this.#destroyed) {
			callback(streamError("E_STREAM_RESET"));
			return;
		}
		writeNativeChunk(h, chunk, callback, (err) => {
			this.#sendError = err;
		});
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
		finishNativeWriter(h, callback, (err) => {
			this.#sendError = err;
		});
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
					nativeHandle?.reset?.(
						this.#sendError ? sendResetCode(this.#sendError) : 0,
					);
				} catch (err) {
					const msg = err instanceof Error ? err.message : String(err);
					console.warn(
						`[webtransport] unidirectional send stream reset on destroy failed: ${msg}`,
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

	[WT_WRITE_ERROR](): Error | null {
		return this.#sessionEnded ? sessionClosedError() : this.#sendError;
	}

	/** The session ended: the next write or end fails (see BidiStream's). */
	[WT_SESSION_END](): void {
		if (this.#sessionEnded || this.writableFinished) return;
		this.#sessionEnded = true;
	}

	[WT_RESET](code?: number): void {
		const resetCode = checkStreamErrorCode(code);
		this.#nativeHandle?.reset(resetCode);
		this.destroy();
	}
}
