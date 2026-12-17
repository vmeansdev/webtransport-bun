import { Writable, type WritableOptions } from "node:stream";
import { checkStreamErrorCode, sendResetCode } from "../../shared/errors.js";
import { endSessionWriters } from "../../shared/session-writable.js";
import { StreamActivity } from "../../shared/stream-idle.js";
import {
	DEFAULT_STRICT_STREAM_ERRORS,
	endsWithSession,
	type Resettable,
	type SessionEndable,
	type StreamHandleId,
	sessionClosedError,
	type WriteErrorSource,
	WT_ENDED_WITH_SESSION,
	WT_RESET,
	WT_SESSION_END,
	WT_WRITE_ERROR,
} from "./stream-common.js";
import {
	finishNodeWriter,
	type NodeSendState,
	reportUnhandledStreamErrors,
	writeNodeChunk,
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
	readonly #activity = new StreamActivity(this);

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
		this.#activity.touch();
		writeNodeChunk(this.#sendState(), chunk, callback, (err) =>
			this.#failSend(err),
		);
	}

	override _final(callback: (error?: Error | null) => void): void {
		this.#activity.touch();
		finishNodeWriter(this.#sendState(), callback, (err) => this.#failSend(err));
	}

	/** A write or finish the session's end failed ends the stream with it. */
	#failSend(err: Error): void {
		this.#sendError = err;
		if (endsWithSession(err)) this[WT_SESSION_END]();
	}

	/** No `sendError`: a failed write destroys this stream (autoDestroy). */
	#sendState(): NodeSendState {
		return {
			sessionEnded: this.#sessionEnded,
			sendError: null,
			handle: this.#destroyed ? null : this.#nativeHandle,
		};
	}

	override _destroy(
		error: Error | null,
		callback: (error?: Error | null) => void,
	): void {
		if (!this.#destroyed) {
			this.#destroyed = true;
			const nativeHandle = this.#nativeHandle;
			// Only this stream's own session ending skips the reset: an
			// E_SESSION_CLOSED passed in from elsewhere (pipeline() relaying
			// another session's end) must not leave the peer a clean FIN.
			const withSession = this.#sessionEnded;
			// Bytes still buffered or in flight are discarded by the destroy:
			// finishing would hand the peer a clean end of truncated data.
			const discardsWrites = this.writableLength > 0;
			if ((error || discardsWrites) && !withSession) {
				try {
					nativeHandle?.reset?.(sendResetCode(this.#sendError));
				} catch (err) {
					const msg = err instanceof Error ? err.message : String(err);
					console.warn(
						`[webtransport] unidirectional send stream reset on destroy failed: ${msg}`,
					);
				}
			}
			// Once the session ended, its streams dispose the handle after the
			// connection closed (see BidiStream's _destroy).
			if (!withSession) {
				try {
					nativeHandle?.dispose?.();
				} catch {
					// Resource disposal is best-effort during stream teardown.
				}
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
		endSessionWriters(this);
	}

	[WT_ENDED_WITH_SESSION](): boolean {
		return this.#sessionEnded;
	}

	[WT_RESET](code?: number): void {
		const resetCode = checkStreamErrorCode(code);
		this.#activity.touch();
		this.#nativeHandle?.reset(resetCode);
		this.destroy();
	}
}
