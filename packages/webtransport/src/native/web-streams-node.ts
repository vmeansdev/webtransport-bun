import type { Duplex, Readable, Writable } from "node:stream";
import { toUint8Array } from "../buffer-source.js";
import {
	E_SESSION_IDLE_TIMEOUT,
	E_STREAM_RESET,
	isIdleTimeoutReason,
	teardownStreamErrorCode,
	WebTransportError,
} from "../errors.js";
import { createNativeByteReadable } from "../native-readable.js";
import type { SendPolicy, SendScheduler } from "../send-scheduler.js";
import {
	type DirectReadable,
	type Resettable,
	type SendAbortable,
	type StopSendable,
	type WriteErrorSource,
	WT_ABORT_SEND,
	WT_DIRECT_READ_OWNER,
	WT_RESET,
	WT_STOP_SENDING,
	WT_WRITE_ERROR,
} from "../streams.js";
import type { ErrorCode } from "../types.js";
import { createW3CMappedError as createMappedError } from "../w3c-client-options.js";
import { toWebTransportError } from "./error-helpers.js";
import type { ClientSession } from "./types-session.js";

/** @internal */
export interface WebTransportStreamHost {
	readonly closed: Promise<{ closeCode?: number; reason?: string }>;
	_getSession(): Promise<ClientSession>;
	_isStrictW3CErrors(): boolean;
	_recordIncomingStreamBytes(bytes: number): void;
}

/** Ends a facade incoming-stream readable once the session's accept loop is over. */
/** @internal */
export async function endIncomingStreams(
	wt: WebTransportStreamHost,
	controller: ReadableStreamDefaultController<any>,
): Promise<void> {
	const info = await wt.closed.catch(() => null);
	if (info && isIdleTimeoutReason(info.reason)) {
		controller.error(
			createMappedError(
				E_SESSION_IDLE_TIMEOUT as ErrorCode,
				info.reason ?? E_SESSION_IDLE_TIMEOUT,
				wt._isStrictW3CErrors(),
			),
		);
		return;
	}
	controller.close();
}

/** @internal */
export function createIncomingBidiStreams(
	wt: WebTransportStreamHost,
): ReadableStream<{
	readable: ReadableStream<Uint8Array>;
	writable: WritableStream<Uint8Array>;
}> {
	// Pull-based: accept from the session only as fast as the consumer reads.
	let iter: AsyncIterator<Duplex> | null = null;
	return new ReadableStream({
		async pull(controller) {
			if (!iter) {
				const s = await wt._getSession();
				iter = s.incomingBidirectionalStreams()[Symbol.asyncIterator]();
			}
			const { value: duplex, done } = await iter.next();
			if (done) {
				await endIncomingStreams(wt, controller);
				return;
			}
			controller.enqueue(
				await nodeDuplexToWebBidi(
					duplex,
					undefined,
					undefined,
					undefined,
					(bytes) => {
						wt._recordIncomingStreamBytes(bytes);
					},
					wt._isStrictW3CErrors(),
				),
			);
		},
		cancel() {
			void iter?.return?.();
		},
	});
}

/** @internal */
export function createIncomingUniStreams(
	wt: WebTransportStreamHost,
): ReadableStream<ReadableStream<Uint8Array>> {
	// Pull-based: accept from the session only as fast as the consumer reads.
	let iter: AsyncIterator<Readable> | null = null;
	return new ReadableStream({
		async pull(controller) {
			if (!iter) {
				const s = await wt._getSession();
				iter = s.incomingUnidirectionalStreams()[Symbol.asyncIterator]();
			}
			const { value: readable, done } = await iter.next();
			if (done) {
				await endIncomingStreams(wt, controller);
				return;
			}
			controller.enqueue(
				nodeReadableToWebReadable(
					readable,
					(bytes) => {
						wt._recordIncomingStreamBytes(bytes);
					},
					wt._isStrictW3CErrors(),
				),
			);
		},
		cancel() {
			void iter?.return?.();
		},
	});
}

/** @internal */
export function nodeDuplexToWebBidi(
	duplex: Duplex,
	scheduler?: SendScheduler,
	policy?: SendPolicy,
	onWriteBytes?: (bytes: number) => void,
	onReadBytes?: (bytes: number) => void,
	strictW3CErrors = false,
	destroyOnReadableCancel = false,
): Promise<{
	readable: ReadableStream<Uint8Array>;
	writable: WritableStream<Uint8Array>;
}> {
	const readable = nodeReadableToWebReadable(
		duplex,
		onReadBytes,
		strictW3CErrors,
		destroyOnReadableCancel,
	);
	const writable = nodeWritableToWebWritable(
		duplex,
		scheduler,
		policy,
		onWriteBytes,
		strictW3CErrors,
	);
	return Promise.resolve({ readable, writable });
}

/**
 * The native-backed client streams' readable: a byte stream pulling the addon
 * directly, with the Node stream kept only as the owner of the handle's
 * lifecycle (see `directReadOwner` in streams.ts). Null for anything without
 * a native handle, which keeps the Node adapter below.
 */
/** @internal */
export function directNativeReadable(
	r: Readable,
	onReadBytes: ((bytes: number) => void) | undefined,
	strictW3CErrors: boolean,
	destroyOnCancel: boolean,
): ReadableStream<Uint8Array> | null {
	const owner = (r as unknown as Partial<DirectReadable>)[WT_DIRECT_READ_OWNER];
	if (typeof owner !== "function") return null;
	const direct = owner.call(r, {
		toError: (err: unknown) => toWebTransportError(err, strictW3CErrors),
		destroyOnCancel,
	});
	if (!direct) return null;
	if (onReadBytes) direct.onBytes = onReadBytes;
	return createNativeByteReadable(direct);
}

/** @internal */
export function nodeReadableToWebReadable(
	r: Readable,
	onReadBytes?: (bytes: number) => void,
	strictW3CErrors = false,
	destroyOnCancel = true,
): ReadableStream<Uint8Array> {
	const direct = directNativeReadable(
		r,
		onReadBytes,
		strictW3CErrors,
		destroyOnCancel,
	);
	if (direct) return direct;
	const stopSendable = r as unknown as Partial<StopSendable>;
	// Pull-based so the web stream's highWaterMark actually bounds buffering:
	// a slow consumer stops pulls, which stops draining the native channel,
	// which lets QUIC flow control push back on the peer. The previous eager
	// start() loop buffered a fast sender unboundedly.
	const iter = r[Symbol.asyncIterator]();
	return new ReadableStream<Uint8Array>({
		async pull(controller) {
			try {
				const { value: chunk, done } = await iter.next();
				if (done) {
					controller.close();
					return;
				}
				const bytes =
					chunk instanceof Uint8Array ? chunk : new Uint8Array(chunk);
				if (onReadBytes) onReadBytes(bytes.byteLength);
				controller.enqueue(bytes);
			} catch (err) {
				controller.error(toWebTransportError(err, strictW3CErrors));
			}
		},
		async cancel(reason) {
			const { code, error } = teardownStreamErrorCode(reason);
			const fn = stopSendable[WT_STOP_SENDING];
			if (typeof fn === "function") fn.call(r, code);
			// Abort the Node/native stream before asking its async iterator to
			// return. A pending iterator.next() owns the N-API stream handle; if
			// return() runs first, cancellation can wait on that read while the
			// native stop/reset signal is still queued behind it.
			if (destroyOnCancel && !r.destroyed) r.destroy();
			await iter.return?.();
			if (error) throw error;
		},
	});
}

/** @internal */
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

export function nodeWritableToWebWritable(
	w: Writable,
	scheduler?: SendScheduler,
	policy?: SendPolicy,
	onWriteBytes?: (bytes: number) => void,
	strictW3CErrors = false,
): WritableStream<Uint8Array> {
	const resettable = w as unknown as Partial<Resettable>;
	return new WritableStream<Uint8Array>({
		async write(chunk) {
			const bytes = toUint8Array(chunk);
			const run = () =>
				new Promise<void>((resolve, reject) => {
					w.write(Buffer.from(bytes), (err: Error | null | undefined) =>
						err ? reject(writeFailureCause(w, err)) : resolve(),
					);
				});
			try {
				if (scheduler && policy) {
					await scheduler.enqueue(policy, run);
				} else {
					await run();
				}
			} catch (err) {
				throw toWebTransportError(err, strictW3CErrors);
			}
			if (onWriteBytes) onWriteBytes(bytes.byteLength);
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
			const abortSend = (w as unknown as Partial<SendAbortable>)[WT_ABORT_SEND];
			const fn = abortSend ?? resettable[WT_RESET];
			if (typeof fn === "function") fn.call(w, code);
			if (error) throw error;
		},
	});
}
