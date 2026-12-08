import type { WasmPayloadReservation, WasmStream } from "../backend.js";
import { toUint8Array } from "../buffer-source.js";
import {
	E_INVALID_ARGUMENT,
	E_SESSION_CLOSED,
	E_STREAM_RESET,
	extractStreamErrorCode,
	WebTransportError,
} from "../errors.js";
import type { SendPolicy, SendScheduler } from "../send-scheduler.js";
import {
	type StreamSinkHandle,
	type StreamSinkOptions,
	validateStreamSinkOptions,
} from "../sink.js";
import { createW3CMappedError } from "../w3c-client-options.js";
import {
	type CapturedWasmChunk,
	openWasmReadSink,
	validateWasmSinkFraming,
} from "../wasm-sink.js";
import type { WebTransportBidirectionalStream } from "./wt-open.js";

/**
 * Wrap a `WasmStream` as a WHATWG `ReadableStream` (enqueue on data, close on
 * fin, error on reset). When the consumer falls behind (desiredSize <= 0) the
 * wasm stream is paused so QUIC flow control throttles the sender; `pull`
 * resumes it.
 */
export function streamReadable(
	stream: WasmStream,
	strictW3CErrors: boolean,
): ReadableStream<Uint8Array> {
	let cancelled = false;
	let pullPending = false;
	let finPending = false;
	let didPull = false;
	let sinkTaken = false;
	const pending: Array<{
		data: Uint8Array;
		fin: boolean;
		reservation?: WasmPayloadReservation;
	}> = [];
	let controller!: ReadableStreamDefaultController<Uint8Array>;

	const releasePending = () => {
		for (const item of pending) item.reservation?.release();
		pending.length = 0;
	};
	const deliver = () => {
		if (cancelled) return;
		if (pending.length === 0) {
			if (finPending) {
				finPending = false;
				pullPending = false;
				try {
					controller.close();
				} catch {}
			}
			return;
		}
		if (!pullPending) return;
		const item = pending.shift();
		if (!item) return;
		pullPending = false;
		try {
			if (item.data.length > 0) controller.enqueue(item.data);
		} finally {
			item.reservation?.release();
		}
		if (item.fin || (finPending && pending.length === 0)) {
			finPending = false;
			controller.close();
		} else if (pending.length === 0) {
			stream.resume();
		}
	};

	const readable = new ReadableStream<Uint8Array>(
		{
			start(sourceController) {
				controller = sourceController;
				stream.onData(
					(data, fin, reservation) => {
						if (cancelled) {
							reservation?.release();
							return;
						}
						if (data.length > 0) {
							pending.push({ data, fin, reservation });
							stream.pause();
						} else {
							reservation?.release();
							if (fin) finPending = true;
						}
						deliver();
					},
					{ retainReservation: true },
				);
				stream.onReset((code) => {
					releasePending();
					try {
						controller.error(
							createW3CMappedError(
								E_STREAM_RESET,
								`${E_STREAM_RESET}: stream reset by peer (code ${code})`,
								strictW3CErrors,
								{ streamErrorCode: code },
							),
						);
					} catch {
						// Already closed/errored — a settled stream stays settled.
					}
				});
			},
			pull() {
				if (sinkTaken) {
					controller.error(new Error("E_SINK_ACTIVE"));
					return;
				}
				didPull = true;
				pullPending = true;
				deliver();
			},
			cancel(reason) {
				cancelled = true;
				releasePending();
				// STOP_SENDING carries the cancel reason's application code, the same
				// mapping the native facade applies to `readable.cancel()`.
				stream.stop(extractStreamErrorCode(reason));
			},
		},
		new CountQueuingStrategy({ highWaterMark: 0 }),
	);
	// Shape parity with the native facades (RFC_STREAM_SINK §7): a wasm
	// readable carries openReadSink too. The takeover is lossless — chunks
	// this adapter already captured (and a pending fin) transfer to the sink
	// with their reservations — but only before the first pull.
	(
		readable as unknown as {
			openReadSink(opts?: StreamSinkOptions): StreamSinkHandle;
		}
	).openReadSink = (opts?: StreamSinkOptions) => {
		// Before anything is taken over: a rejected option must leave the
		// readable exactly as it was.
		validateStreamSinkOptions(opts);
		validateWasmSinkFraming(opts);
		if (didPull || cancelled || sinkTaken) {
			throw new Error("E_SINK_READ_ACTIVE");
		}
		sinkTaken = true;
		cancelled = true; // this adapter is out of the delivery path for good
		const handover: CapturedWasmChunk[] = pending.splice(0);
		if (finPending) handover.push({ data: new Uint8Array(0), fin: true });
		finPending = false;
		return openWasmReadSink(stream, opts, handover);
	};
	return readable;
}

/**
 * Wrap a `WasmStream` as a WHATWG `WritableStream`. `write` resolves only once
 * EVERY byte is accepted by the QUIC send buffer.
 */
export function streamWritable(
	stream: WasmStream,
	scheduler?: SendScheduler,
	policy?: SendPolicy,
	onBytesSent?: (bytes: number) => void,
): WritableStream<Uint8Array> {
	return new WritableStream<Uint8Array>({
		write(chunk) {
			// Taken by underlying bytes once, before any length arithmetic. No
			// copy: the sink's write promise stays pending until writeAll has
			// handed every byte to the engine (which snapshots before yielding).
			const bytes = toUint8Array(chunk);
			const run = async () => {
				await stream.writeAll(bytes);
				onBytesSent?.(bytes.byteLength);
			};
			if (scheduler && policy) {
				return scheduler.enqueue(policy, run);
			}
			return run();
		},
		close() {
			stream.finish();
		},
		abort(reason) {
			stream.reset(extractStreamErrorCode(reason));
		},
	});
}

export function toBidi(
	stream: WasmStream,
	strictW3CErrors: boolean,
	scheduler?: SendScheduler,
	policy?: SendPolicy,
	onBytesSent?: (bytes: number) => void,
): WebTransportBidirectionalStream {
	return {
		readable: streamReadable(stream, strictW3CErrors),
		writable: streamWritable(stream, scheduler, policy, onBytesSent),
	};
}
