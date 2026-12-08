import { Writable, type WritableOptions } from "node:stream";
import { checkStreamErrorCode } from "../errors.js";
import {
	DEFAULT_STRICT_STREAM_ERRORS,
	finishNativeSendHandle,
	normalizeError,
	type Resettable,
	type SessionEndable,
	type StreamHandleId,
	SUPPRESS_UNHANDLED_STREAM_ERROR_LOGS,
	sendResetCode,
	sessionClosedError,
	streamError,
	type WriteErrorSource,
	WT_RESET,
	WT_SESSION_END,
	WT_WRITE_ERROR,
} from "./stream-common.js";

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
		this.on("error", (err) => {
			if (this.listenerCount("error") > 1) return;
			const e = normalizeError(err);
			if (!SUPPRESS_UNHANDLED_STREAM_ERROR_LOGS) {
				console.warn(
					`[webtransport] unhandled unidirectional send stream error: ${e.message}`,
				);
			}
			if (this.#strictStreamErrors)
				queueMicrotask(() => {
					throw e;
				});
		});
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
		const fail = (reason: unknown): void => {
			const err = streamError(reason);
			this.#sendError = err;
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
			this.#sendError = err;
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
