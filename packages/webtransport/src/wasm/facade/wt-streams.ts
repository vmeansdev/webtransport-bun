import type { WasmPayloadReservation, WasmStream } from "../api.js";
import {
	type ByteController,
	closeByteStream,
	readMayBeWaiting,
} from "../../shared/byte-stream.js";
import {
	E_SESSION_CLOSED,
	E_STREAM_RESET,
	teardownStreamErrorCode,
} from "../../shared/errors.js";
import type { SendPolicy, SendScheduler } from "../../shared/send-scheduler.js";
import {
	type StreamSinkHandle,
	type StreamSinkOptions,
	validateStreamSinkOptions,
} from "../../sink/sink.js";
import { createW3CMappedError } from "../../shared/options/w3c-client-options.js";
import {
	type CapturedWasmChunk,
	openWasmReadSink,
	validateWasmSinkFraming,
} from "../../sink/wasm-sink.js";
import type { WebTransportBidirectionalStream } from "./wt-open.js";
import { streamWritable } from "./wt-writable.js";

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
	let again = false;
	let finPending = false;
	// Closing the byte controller can consume an empty FIN before a pull.
	// A later sink still owns that EOF, unless the session ended first.
	let closedBeforePull = false;
	let terminalError: ReturnType<typeof createW3CMappedError> | undefined;
	let didPull = false;
	let sinkTaken = false;
	const pending: Array<{
		data: Uint8Array;
		fin: boolean;
		reservation?: WasmPayloadReservation;
	}> = [];
	const queued: WasmPayloadReservation[] = [];
	let controller!: ByteController;
	// Settles the pending pull once a chunk, the end or an error answers the
	// read it was made for; until then a read is outstanding and the stream
	// is not idle. A pending pull also makes Bun pull again for a read that
	// arrives meanwhile, as on native (native-readable.ts).
	let answer: (() => void) | null = null;
	const answerPull = () => {
		const resolve = answer;
		if (!resolve) return;
		answer = null;
		stream._activity.disengage();
		resolve();
	};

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
	const failReadable = (error: ReturnType<typeof createW3CMappedError>) => {
		if (terminalError || cancelled) return;
		terminalError = error;
		releasePending();
		settle();
		answerPull();
		try {
			controller.error(error);
		} catch {
			// The web controller may already have closed on an unread FIN.
		}
	};
	const endWithSession = () =>
		failReadable(
			createW3CMappedError(
				E_SESSION_CLOSED,
				`${E_SESSION_CLOSED}: the stream's session has ended`,
				strictW3CErrors,
			),
		);
	const settle = () => {
		live?.delete(endWithSession);
	};
	const close = () => {
		settle();
		releaseQueued();
		answerPull();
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
			stream._activity.touch();
			item.reservation?.release();
		} else {
			wanted = false;
			if (item.reservation) queued.push(item.reservation);
		}
		answerPull();
	};
	const deliverOnce = () => {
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
			closedBeforePull = !didPull;
			wanted = false;
			try {
				close();
			} catch {}
		} else if (wanted) {
			stream.resume();
		}
	};
	const deliver = () => {
		// Re-entered from inside this loop (Node pulls again from inside
		// enqueue; resume() hands over data the transport buffered while the
		// stream was paused), the call only asks the loop to run again.
		if (cancelled) return;
		if (delivering) {
			again = true;
			return;
		}
		delivering = true;
		try {
			do {
				again = false;
				deliverOnce();
			} while (again && !cancelled);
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
						if (cancelled || terminalError) {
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
					{ retainReservation: true, wrapped: true },
				);
				if (!closedBeforePull) live?.add(endWithSession);
				stream.onReset((code) => {
					failReadable(
						createW3CMappedError(
							E_STREAM_RESET,
							`${E_STREAM_RESET}: stream reset by peer (code ${code})`,
							strictW3CErrors,
							{ streamErrorCode: code },
						),
					);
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
				stream._activity.engage();
				const answered = new Promise<void>((resolve) => {
					answer = resolve;
				});
				try {
					releaseQueued();
					deliver();
				} catch (error) {
					answerPull();
					throw error;
				}
				return answered;
			},
			cancel(reason: unknown) {
				cancelled = true;
				releasePending();
				settle();
				answerPull();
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
		stream._activity.touch();
		if (didPull || cancelled || sinkTaken) {
			throw new Error("E_SINK_READ_ACTIVE");
		}
		// An empty FIN unregisters the web controller. Consult the session
		// directly so idle completed streams need no strong live-set entry.
		if (!terminalError && stream._isSessionEnded()) endWithSession();
		if (terminalError) throw terminalError;
		sinkTaken = true;
		settle();
		cancelled = true; // this adapter is out of the delivery path for good
		const handover: CapturedWasmChunk[] = pending.splice(0);
		if (finPending || closedBeforePull)
			handover.push({ data: new Uint8Array(0), fin: true });
		finPending = false;
		return stream._activity.attachSink(
			openWasmReadSink(stream, opts, handover),
		);
	};
	return readable;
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
