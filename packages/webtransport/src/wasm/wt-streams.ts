import type { WasmPayloadReservation, WasmStream } from "../backend.js";
import { toUint8Array } from "../buffer-source.js";
import {
	type ByteController,
	closeByteStream,
	readMayBeWaiting,
} from "../byte-stream.js";
import {
	E_SESSION_CLOSED,
	E_STREAM_RESET,
	teardownStreamErrorCode,
} from "../errors.js";
import type { SendPolicy, SendScheduler } from "../send-scheduler.js";
import {
	type StreamSinkHandle,
	type StreamSinkOptions,
	validateStreamSinkOptions,
} from "../sink.js";
import {
	createW3CMappedError,
	withW3CBrowserName,
} from "../w3c-client-options.js";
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
	live?: Set<() => void>,
): ReadableStream<Uint8Array> {
	let cancelled = false;
	// A read may be waiting. pull() sets it; Bun pulls a byte stream once for
	// several waiting reads and never again after serving one (the spec pulls
	// again), so after each enqueue `deliver` decides it from the queue: a
	// chunk a waiting read took leaves the queue empty, one nobody waited for
	// sits in it. The chunk that lands there keeps its reservation until the
	// next pull, which comes only once the queue is drained.
	let wanted = false;
	let delivering = false;
	let finPending = false;
	let didPull = false;
	let sinkTaken = false;
	const pending: Array<{
		data: Uint8Array;
		fin: boolean;
		reservation?: WasmPayloadReservation;
	}> = [];
	const queued: WasmPayloadReservation[] = [];
	let controller!: ByteController;

	const releaseQueued = () => {
		for (const reservation of queued) reservation.release();
		queued.length = 0;
	};
	const releasePending = () => {
		for (const item of pending) item.reservation?.release();
		pending.length = 0;
		releaseQueued();
	};
	// Ends the readable when its session ends, even after the transport
	// finished the stream: bytes and a FIN not yet delivered are discarded
	// (docs/SPEC.md, "Streams at session end").
	const endWithSession = () => {
		releasePending();
		settle();
		try {
			controller.error(
				createW3CMappedError(
					E_SESSION_CLOSED,
					`${E_SESSION_CLOSED}: the stream's session has ended`,
					strictW3CErrors,
				),
			);
		} catch {
			// Already closed or errored: a settled stream stays settled.
		}
	};
	const settle = () => {
		live?.delete(endWithSession);
	};
	const close = () => {
		settle();
		releaseQueued();
		closeByteStream(controller);
	};
	const serve = (item: (typeof pending)[number]) => {
		try {
			if (item.data.length > 0) controller.enqueue(item.data);
		} catch (error) {
			item.reservation?.release();
			throw error;
		}
		if (readMayBeWaiting(controller)) {
			item.reservation?.release();
		} else {
			wanted = false;
			if (item.reservation) queued.push(item.reservation);
		}
	};
	const deliver = () => {
		// Node pulls again from inside enqueue; that pull only sets `wanted`
		// and this loop serves it.
		if (cancelled || delivering) return;
		delivering = true;
		try {
			while (wanted && pending.length > 0) {
				const item = pending.shift() as (typeof pending)[number];
				serve(item);
				if (item.fin) {
					finPending = true;
					break;
				}
			}
			if (pending.length > 0) return;
			if (finPending) {
				finPending = false;
				wanted = false;
				try {
					close();
				} catch {}
			} else if (wanted) {
				stream.resume();
			}
		} finally {
			delivering = false;
		}
	};

	// A readable byte stream, as W3C specifies receive streams, so a BYOB
	// reader works. `highWaterMark: 0` keeps backpressure as it was: the
	// stream is pulled only while a reader waits. `enqueue` transfers each
	// chunk's buffer, which is the chunk's own copy out of the engine.
	// Bun's `UnderlyingSource` type does not model `type: "bytes"` (see
	// native-readable.ts), hence the cast.
	const readable = new ReadableStream<Uint8Array>(
		{
			type: "bytes",
			start(sourceController: ByteController) {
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
				live?.add(endWithSession);
				stream.onReset((code) => {
					releasePending();
					settle();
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
				stream.onSessionEnded(endWithSession);
			},
			pull() {
				if (sinkTaken) {
					controller.error(new Error("E_SINK_ACTIVE"));
					return;
				}
				didPull = true;
				wanted = true;
				releaseQueued();
				deliver();
			},
			cancel(reason: unknown) {
				cancelled = true;
				releasePending();
				settle();
				// STOP_SENDING carries the cancel reason's application code, the same
				// mapping the native facade applies to `readable.cancel()`.
				const { code, error } = teardownStreamErrorCode(reason);
				stream.stop(code);
				if (error) throw error;
			},
		} as unknown as object,
		{ highWaterMark: 0 },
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
	strictW3CErrors: boolean,
	scheduler?: SendScheduler,
	policy?: SendPolicy,
	onBytesSent?: (bytes: number) => void,
): WritableStream<Uint8Array> {
	const named = (error: unknown) => withW3CBrowserName(error, strictW3CErrors);
	return new WritableStream<Uint8Array>({
		write(chunk) {
			// Taken by underlying bytes once, before any length arithmetic. No
			// copy: the sink's write promise stays pending until writeAll has
			// handed every byte to the engine (which snapshots before yielding).
			const bytes = toUint8Array(chunk);
			const run = async () => {
				try {
					await stream.writeAll(bytes);
				} catch (error) {
					throw named(error);
				}
				onBytesSent?.(bytes.byteLength);
			};
			if (scheduler && policy) {
				return scheduler.enqueue(policy, run);
			}
			return run();
		},
		close() {
			try {
				stream.finish();
			} catch (error) {
				throw named(error);
			}
		},
		abort(reason) {
			const { code, error } = teardownStreamErrorCode(reason);
			stream.reset(code);
			if (error) throw error;
		},
	});
}

export function toBidi(
	stream: WasmStream,
	strictW3CErrors: boolean,
	live: Set<() => void>,
	scheduler?: SendScheduler,
	policy?: SendPolicy,
	onBytesSent?: (bytes: number) => void,
): WebTransportBidirectionalStream {
	return {
		readable: streamReadable(stream, strictW3CErrors, live),
		writable: streamWritable(
			stream,
			strictW3CErrors,
			scheduler,
			policy,
			onBytesSent,
		),
	};
}
