import { Writable, type WritableOptions } from "node:stream";
import {
	DEFAULT_STRICT_STREAM_ERRORS,
	finishNativeSendHandle,
	normalizeError,
	type Resettable,
	type StreamHandleId,
	SUPPRESS_UNHANDLED_STREAM_ERROR_LOGS,
	sendResetCode,
	streamError,
	WT_RESET,
} from "./stream-common.js";

export interface SendStreamOptions extends WritableOptions {
	handleId: StreamHandleId;
	nativeHandle?: any;
	strictStreamErrors?: boolean;
}

export class SendStream extends Writable implements Resettable {
	private readonly _handleId: StreamHandleId;
	#nativeHandle: any;
	#destroyed = false;
	/** The failure whose peer code the destroy-time reset echoes. */
	#sendError: Error | null = null;
	#strictStreamErrors = DEFAULT_STRICT_STREAM_ERRORS;

	constructor(opts: SendStreamOptions) {
		super({
			...opts,
			autoDestroy: true,
			highWaterMark: opts.highWaterMark ?? 256 * 1024,
		});
		this._handleId = opts.handleId;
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
		try {
			const finishFn = h.finishWait ?? h.finish;
			if (typeof finishFn !== "function") {
				callback();
				return;
			}
			const ret = finishFn.call(h);
			if (ret && typeof ret.then === "function") {
				ret.then(
					(code: string | null | undefined) =>
						typeof code === "string" ? fail(code) : callback(),
					fail,
				);
				return;
			}
			callback();
		} catch (err) {
			fail(err);
		}
	}

	override _destroy(
		error: Error | null,
		callback: (error?: Error | null) => void,
	): void {
		if (!this.#destroyed) {
			this.#destroyed = true;
			const nativeHandle = this.#nativeHandle;
			if (error) {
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

	[WT_RESET](code?: number): void {
		this.#nativeHandle?.reset(code ?? 0);
		this.destroy();
	}
}

// ---------------------------------------------------------------------------
// Incoming uni stream (Readable)
// ---------------------------------------------------------------------------
