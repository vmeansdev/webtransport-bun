import type { Duplex, Readable } from "node:stream";
import {
	E_SESSION_IDLE_TIMEOUT,
	isIdleTimeoutReason,
	teardownStreamErrorCode,
} from "../../shared/errors.js";
import type {
	FacadeReceiveStream,
	WebTransportSendStream,
} from "../../shared/facade-streams.js";
import { createW3CMappedError as createMappedError } from "../../shared/options/w3c-client-options.js";
import { ReceiveProgress } from "../../shared/receive-progress.js";
import type { SendPolicy, SendScheduler } from "../../shared/send-scheduler.js";
import { activityOf } from "../../shared/stream-idle.js";
import type { ErrorCode } from "../../shared/types.js";
import { toWebTransportError } from "../error-helpers.js";
import { createNativeByteReadable } from "../recv/native-readable.js";
import {
	type DirectReadable,
	type StopSendable,
	WT_DIRECT_READ_OWNER,
	WT_STOP_SENDING,
} from "../streams/streams.js";
import type { ClientSession } from "../types/types-session.js";
import {
	adoptNodeStreamErrors,
	nodeWritableToWebWritable,
} from "./web-streams-node-writable.js";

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
	scheduler?: SendScheduler,
): ReadableStream<{
	readable: FacadeReceiveStream;
	writable: WebTransportSendStream;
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
					scheduler,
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
): ReadableStream<FacadeReceiveStream> {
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
	readable: FacadeReceiveStream;
	writable: WebTransportSendStream;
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
): FacadeReceiveStream | null {
	const owner = (r as unknown as Partial<DirectReadable>)[WT_DIRECT_READ_OWNER];
	if (typeof owner !== "function") return null;
	const direct = owner.call(r, {
		toError: (err: unknown) => toWebTransportError(err, strictW3CErrors),
		destroyOnCancel,
	});
	if (!direct) return null;
	// A read asked for and a read served are the application's activity.
	const activity = activityOf(r);
	const onRead = direct.onRead;
	direct.onRead = () => {
		activity?.touch();
		onRead?.();
	};
	direct.onBytes = (bytes) => {
		activity?.touch();
		onReadBytes?.(bytes);
	};
	if (activity) {
		direct.onPullStart = () => activity.engage();
		direct.onPullEnd = () => activity.disengage();
	}
	const stats = new ReceiveProgress();
	return stats.attach(createNativeByteReadable(direct, stats));
}

/** @internal */
export function nodeReadableToWebReadable(
	r: Readable,
	onReadBytes?: (bytes: number) => void,
	strictW3CErrors = false,
	destroyOnCancel = true,
): FacadeReceiveStream {
	adoptNodeStreamErrors(r);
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
	const stats = new ReceiveProgress();
	let controller!: ReturnType<ReceiveProgress["controller"]>;
	let cancelled = false;
	return stats.attach(
		new ReadableStream<Uint8Array>(
			{
				start(source) {
					// Zero HWM allows at most one buffered chunk when a reader
					// releases its lock mid-pull. Convert the default controller's
					// chunk count to bytes without retaining or detaching its view.
					let length = 0;
					controller = stats.controller({
						get desiredSize() {
							const size = source.desiredSize;
							return size !== null && size < 0 ? -length : size;
						},
						enqueue(chunk) {
							length = chunk.byteLength;
							source.enqueue(chunk);
						},
						close: () => source.close(),
						error: (error) => source.error(error),
					});
				},
				async pull() {
					try {
						const { value: chunk, done } = await iter.next();
						if (cancelled) return;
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
					cancelled = true;
					stats.cancelled();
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
			},
			{ highWaterMark: 0 },
		),
	);
}
