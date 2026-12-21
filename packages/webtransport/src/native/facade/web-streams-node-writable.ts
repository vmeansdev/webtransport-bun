import type { Readable, Writable } from "node:stream";
import { toUint8Array } from "../../shared/buffer-source.js";
import {
	E_STREAM_RESET,
	teardownStreamErrorCode,
	WebTransportError,
} from "../../shared/errors.js";
import {
	exposeSendStream,
	type WebTransportSendStream,
} from "../../shared/facade-streams.js";
import type { SendPolicy, SendScheduler } from "../../shared/send-scheduler.js";
import { sessionWritable } from "../../shared/session-writable.js";
import type { ErrorCode } from "../../shared/types.js";
import { toWebTransportError } from "../error-helpers.js";
import {
	type SessionEndable,
	WT_ENDED_WITH_SESSION,
} from "../streams/stream-common.js";
import {
	type Resettable,
	type SendAbortable,
	type WriteErrorSource,
	WT_ABORT_SEND,
	WT_RESET,
	WT_WRITE_ERROR,
} from "../streams/streams.js";

/**
 * Node refuses a write on a destroyed stream with `ERR_STREAM_DESTROYED`
 * before `_write` runs; report what ended the sending half instead.
 */
function writeFailureCause(w: Writable, err: Error): Error {
	if ((err as { code?: unknown }).code !== "ERR_STREAM_DESTROYED") return err;
	const recorded = (w as unknown as Partial<WriteErrorSource>)[
		WT_WRITE_ERROR
	]?.call(w);
	return (
		recorded ??
		w.errored ??
		new WebTransportError(E_STREAM_RESET as ErrorCode, "E_STREAM_RESET")
	);
}

/**
 * Each web writable's Node stream, kept alive by the writable alone. A write
 * that throws (a chunk that is not a BufferSource) errors the writable, which
 * then drops its sink and with it the only other reference to the Node
 * stream: the collector would release a stream the application still holds,
 * and the native finaliser end it on the wire.
 */
const nodeWritables = new WeakMap<WritableStream<Uint8Array>, Writable>();

const facadeOwned = new WeakSet<Writable | Readable>();

/**
 * A web stream reports the Node stream's errors through its own rejected
 * promises, and the application cannot reach the Node stream to listen on it.
 * Listening here keeps an error the application handled through those
 * promises from being reported as an unhandled stream error.
 * @internal
 */
export function adoptNodeStreamErrors(stream: Writable | Readable): void {
	if (facadeOwned.has(stream)) return;
	facadeOwned.add(stream);
	stream.on("error", () => {});
}

/** @internal */
export function nodeWritableToWebWritable(
	w: Writable,
	scheduler?: SendScheduler,
	policy: SendPolicy = { groupId: 0, sendOrder: 0 },
	onWriteBytes?: (bytes: number) => void,
	strictW3CErrors = false,
): WebTransportSendStream {
	const progress = { bytesWritten: 0 };
	adoptNodeStreamErrors(w);
	const resettable = w as unknown as Partial<Resettable>;
	const writable = sessionWritable(
		w,
		(w as unknown as Partial<SessionEndable>)[WT_ENDED_WITH_SESSION]?.() ??
			false,
		strictW3CErrors,
		{
			async write(chunk) {
				const bytes = toUint8Array(chunk);
				const length = bytes.byteLength;
				const run = () =>
					new Promise<void>((resolve, reject) => {
						w.write(Buffer.from(bytes), (err: Error | null | undefined) =>
							err ? reject(writeFailureCause(w, err)) : resolve(),
						);
					});
				try {
					if (scheduler) {
						await scheduler.enqueue(policy, run);
					} else {
						await run();
					}
				} catch (err) {
					throw toWebTransportError(err, strictW3CErrors);
				}
				progress.bytesWritten += length;
				onWriteBytes?.(length);
			},
			close() {
				// Node never calls back an `end()` on a destroyed stream.
				if (w.destroyed) {
					const cause =
						(w as unknown as Partial<WriteErrorSource>)[WT_WRITE_ERROR]?.call(
							w,
						) ?? new WebTransportError(E_STREAM_RESET as ErrorCode);
					return Promise.reject(toWebTransportError(cause, strictW3CErrors));
				}
				return new Promise<void>((resolve, reject) => {
					w.end((err: Error | null | undefined) => {
						if (err) {
							reject(
								toWebTransportError(writeFailureCause(w, err), strictW3CErrors),
							);
							return;
						}
						resolve();
					});
				});
			},
			abort(reason) {
				const { code, error } = teardownStreamErrorCode(reason);
				// A bidi stream's writable resets its sending half alone (W3C).
				const abortSend = (w as unknown as Partial<SendAbortable>)[
					WT_ABORT_SEND
				];
				const fn = abortSend ?? resettable[WT_RESET];
				if (typeof fn === "function") fn.call(w, code);
				if (error) throw error;
			},
		},
	);
	nodeWritables.set(writable, w);
	return exposeSendStream(writable, policy, progress, scheduler);
}
