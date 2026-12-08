// Wasm implementation of the W3C `WebTransport` API.
//
// Wraps a `WasmSession` (the callback-driven wasm facade) so it satisfies
// the native W3C WebTransport shape (ReadableStream/WritableStream).

import type {
	WasmConnectionStats,
	WasmPayloadReservation,
	WasmSession,
	WasmStream,
} from "./backend.js";
import { toUint8Array } from "./buffer-source.js";
import { validateCloseInfo } from "./close-info.js";
import {
	E_BACKPRESSURE_TIMEOUT,
	E_INVALID_ARGUMENT,
	E_LIMIT_EXCEEDED,
	E_QUEUE_FULL,
	E_SESSION_CLOSED,
	E_SESSION_IDLE_TIMEOUT,
	E_STREAM_RESET,
	isIdleTimeoutReason,
	teardownStreamErrorCode,
	WebTransportError,
} from "./errors.js";
import { type ByteController, closeByteStream } from "./native-readable.js";
import {
	type SendPolicy,
	SendScheduler,
	webIdlLongLong,
} from "./send-scheduler.js";
import {
	type StreamSinkHandle,
	type StreamSinkOptions,
	validateStreamSinkOptions,
} from "./sink.js";
import type { WebTransportCloseInfo } from "./types.js";
import {
	createW3CMappedError,
	validateW3CWrapOptions,
	type W3CCongestionControl,
	type W3CDatagramsReadableType,
	type W3CWrapOptions,
	withW3CBrowserName,
} from "./w3c-client-options.js";
import {
	type CapturedWasmChunk,
	openWasmReadSink,
	validateWasmSinkFraming,
} from "./wasm-sink.js";

/** A bidirectional stream as a pair of WHATWG streams. */
export interface WebTransportBidirectionalStream {
	readonly readable: ReadableStream<Uint8Array>;
	readonly writable: WritableStream<Uint8Array>;
}

export type WebTransportDatagramDuplexStream = {
	readonly readable: ReadableStream<Uint8Array>;
	readonly writable: WritableStream<Uint8Array>;
	createWritable(options?: {
		sendGroup?: unknown | null;
		sendOrder?: number;
	}): WritableStream<Uint8Array>;
	readonly maxDatagramSize: number;
};

/**
 * Options for {@link WasmWebTransport}, which wraps a session that is already
 * connected: only what applies to the facade. Connect-time options
 * (`congestionControl`, `allowPooling`, `requireUnreliable`,
 * `serverCertificateHashes`, `tls`, `limits`) are refused with
 * `E_INVALID_ARGUMENT`; pass them to `connectWasm`.
 */
export type WasmWebTransportOptions = W3CWrapOptions;

type StreamOpenOptions = {
	waitUntilAvailable?: boolean;
	sendOrder?: number;
	sendGroup?: WasmWebTransportSendGroup | null;
};

const sendGroupKey = Symbol("WasmWebTransportSendGroup");

/**
 * Send-group handle, as the native `WebTransportSendGroup`. It has no
 * constructor: get one from {@link WasmWebTransport.createSendGroup};
 * `new WasmWebTransportSendGroup()` throws `TypeError`.
 */
export class WasmWebTransportSendGroup {
	private readonly transport: WasmWebTransport;
	private readonly id: number;

	private constructor(key: unknown, transport: WasmWebTransport, id: number) {
		if (key !== sendGroupKey) throw new TypeError("Illegal constructor");
		this.transport = transport;
		this.id = id;
	}

	/** @internal */
	static _create(
		transport: WasmWebTransport,
		id: number,
	): WasmWebTransportSendGroup {
		return new WasmWebTransportSendGroup(sendGroupKey, transport, id);
	}

	/** @internal */
	_getId(): number {
		return this.id;
	}

	/** @internal */
	_getTransport(): WasmWebTransport {
		return this.transport;
	}

	async getStats(): Promise<{
		bytesSent?: number;
		bytesAcknowledged?: number;
	}> {
		return this.transport._getSendGroupStats(this.id);
	}
}

function shouldRetryStreamOpen(err: unknown): boolean {
	if (!(err instanceof WebTransportError)) {
		const msg = err instanceof Error ? err.message : String(err);
		return (
			msg.includes(E_LIMIT_EXCEEDED) ||
			msg.includes(E_QUEUE_FULL) ||
			msg.includes(E_BACKPRESSURE_TIMEOUT)
		);
	}
	return (
		err.code === E_LIMIT_EXCEEDED ||
		err.code === E_QUEUE_FULL ||
		err.code === E_BACKPRESSURE_TIMEOUT
	);
}

function sleep(ms: number): Promise<void> {
	return new Promise((resolve) => setTimeout(resolve, ms));
}

async function openStreamWithWait<T>(
	openFn: () => T,
	retryFn: () => T,
	options: StreamOpenOptions | undefined,
	backpressureTimeoutMs: number,
	isClosed: () => boolean,
	strictW3CErrors: boolean,
): Promise<T> {
	const wait = options?.waitUntilAvailable;
	if (wait !== undefined && typeof wait !== "boolean") {
		throw createW3CMappedError(
			E_INVALID_ARGUMENT,
			"waitUntilAvailable must be a boolean",
			strictW3CErrors,
		);
	}
	if (!wait) return openFn();

	const started = Date.now();
	let backoffMs = 2;
	// Only the first refusal counts in limitExceededCount, as on native.
	let open = openFn;
	while (true) {
		if (isClosed()) {
			throw new WebTransportError(E_SESSION_CLOSED);
		}
		try {
			return open();
		} catch (err) {
			if (!shouldRetryStreamOpen(err)) throw err;
			const elapsed = Date.now() - started;
			if (elapsed >= backpressureTimeoutMs) {
				throw new WebTransportError(
					E_BACKPRESSURE_TIMEOUT,
					`E_BACKPRESSURE_TIMEOUT: waitUntilAvailable timed out after ${backpressureTimeoutMs}ms`,
				);
			}
			const remaining = Math.max(1, backpressureTimeoutMs - elapsed);
			await sleep(Math.min(backoffMs, remaining));
			backoffMs = Math.min(backoffMs * 2, 50);
			open = retryFn;
		}
	}
}

/**
 * Wrap a `WasmStream` as a WHATWG `ReadableStream` (enqueue on data, close on
 * fin, error on reset). When the consumer falls behind (desiredSize <= 0) the
 * wasm stream is paused so QUIC flow control throttles the sender; `pull`
 * resumes it.
 */
function streamReadable(
	stream: WasmStream,
	strictW3CErrors: boolean,
	live?: Set<() => void>,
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
	let controller!: ByteController;

	const releasePending = () => {
		for (const item of pending) item.reservation?.release();
		pending.length = 0;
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
		closeByteStream(controller);
	};
	const deliver = () => {
		if (cancelled) return;
		if (pending.length === 0) {
			if (finPending) {
				finPending = false;
				pullPending = false;
				try {
					close();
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
			close();
		} else if (pending.length === 0) {
			stream.resume();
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
				pullPending = true;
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
function streamWritable(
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

function toBidi(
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

/**
 * Fixed internal bounds of the incoming datagram queue: the fixed equivalent of
 * W3C `incomingHighWaterMark`, which is not exposed. Both are small next to the
 * per-session byte budget (2 MiB by default) the queue draws from, so a slow
 * reader can never pin the whole budget. When either is exceeded the OLDEST
 * entry is dropped and its reservation released at once.
 */
export const DATAGRAM_QUEUE_MAX_ITEMS = 256;
export const DATAGRAM_QUEUE_MAX_BYTES = 256 * 1024;

/**
 * Count a datagram dropped at the facade in the manager's `datagramsDropped`.
 * A scripted session double may omit the hook; its drops go uncounted.
 */
function recordFacadeDatagramDrop(session: WasmSession): void {
	session.recordDatagramDropped?.();
}

function createDatagramReadable(
	session: WasmSession,
	readableType: W3CDatagramsReadableType,
): {
	readable: ReadableStream<Uint8Array>;
	close: () => void;
	fail: (error: unknown) => void;
} {
	// Within the session's own byte budget: half of it at most, so a small
	// configured budget is never exceeded by the facade queue. Never below one
	// datagram (or the whole budget if that is smaller), or nothing could queue.
	const sessionBudget = session.maxQueuedBytesPerSession ?? Infinity;
	let oneDatagram = 0;
	try {
		oneDatagram = session.maxDatagramSize ?? 0;
	} catch {
		// A scripted session double without a manager has no live path size.
	}
	const maxQueuedBytes = Math.max(
		Math.min(DATAGRAM_QUEUE_MAX_BYTES, Math.floor(sessionBudget / 2)),
		Math.min(sessionBudget, oneDatagram),
	);
	let datagramPullPending = false;
	let queuedBytes = 0;
	const pendingDatagrams: Array<{
		data: Uint8Array;
		reservation?: WasmPayloadReservation;
	}> = [];
	let datagramsController:
		| ReadableStreamDefaultController<Uint8Array>
		| ReadableByteStreamController
		| null = null;
	let terminated = false;

	const releasePending = () => {
		for (const item of pendingDatagrams) item.reservation?.release();
		pendingDatagrams.length = 0;
		queuedBytes = 0;
	};

	const dropOldest = () => {
		const oldest = pendingDatagrams.shift();
		if (!oldest) return;
		queuedBytes -= oldest.data.byteLength;
		oldest.reservation?.release();
		recordFacadeDatagramDrop(session);
	};

	const deliverDatagram = () => {
		if (!datagramPullPending || pendingDatagrams.length === 0) return;
		const item = pendingDatagrams.shift();
		if (!item || !datagramsController) return;
		queuedBytes -= item.data.byteLength;
		datagramPullPending = false;
		try {
			const byteController =
				datagramsController as ReadableByteStreamController;
			if (
				readableType === "bytes" &&
				byteController.byobRequest &&
				byteController.byobRequest.view
			) {
				const view = byteController.byobRequest.view as Uint8Array;
				if (view.byteLength < item.data.length) {
					item.reservation?.release();
					throw new RangeError("BYOB buffer smaller than datagram size");
				}
				view.set(item.data.subarray(0, item.data.length));
				byteController.byobRequest.respond(item.data.length);
				return;
			}
			datagramsController.enqueue(
				item.data as Uint8Array<ArrayBuffer> & ArrayBufferView<ArrayBuffer>,
			);
		} finally {
			item.reservation?.release();
		}
	};

	// Subscribed at construction, so datagrams that arrive before the app starts
	// reading are queued (up to the bound) the way the native engine queues
	// them. The bound keeps a consumer that never reads from pinning the
	// connection's inbound byte budget, which streams share.
	const onArrival = (
		data: Uint8Array,
		reservation?: WasmPayloadReservation,
	) => {
		if (terminated) {
			reservation?.release();
			recordFacadeDatagramDrop(session);
			return;
		}
		pendingDatagrams.push({ data, reservation });
		queuedBytes += data.byteLength;
		while (
			pendingDatagrams.length > DATAGRAM_QUEUE_MAX_ITEMS ||
			queuedBytes > maxQueuedBytes
		) {
			dropOldest();
		}
		try {
			deliverDatagram();
		} catch (error) {
			try {
				datagramsController?.error(error);
			} catch {}
		}
	};
	session.onDatagram(onArrival, { retainReservation: true });

	// After cancel, close or failure nothing can consume a datagram. The session
	// needs a callback installed to release them on arrival: without one it
	// queues them itself and closes the session once its own byte budget is full.
	const dropUnread = (_data: Uint8Array) => {
		recordFacadeDatagramDrop(session);
	};

	const pull = (
		controller:
			| ReadableStreamDefaultController<Uint8Array>
			| ReadableByteStreamController,
	) => {
		datagramsController = controller;
		datagramPullPending = true;
		deliverDatagram();
	};

	const cancel = () => {
		terminated = true;
		releasePending();
		session.onDatagram(dropUnread);
	};

	// Bun's `UnderlyingSource` type doesn't model `type: "bytes"` sources (its
	// docs say the mode "is not currently supported"), and this package's
	// tsconfig omits the DOM lib that defines `UnderlyingByteSource`. Bun's
	// runtime does support it, so bypass the constructor's overloads here.
	const readable =
		readableType === "bytes"
			? new ReadableStream<Uint8Array>(
					{
						type: "bytes",
						start(c: ReadableByteStreamController) {
							datagramsController = c;
						},
						pull,
						cancel,
					} as unknown as object,
					{ highWaterMark: 0 },
				)
			: new ReadableStream<Uint8Array>(
					{
						start(c: ReadableStreamDefaultController<Uint8Array>) {
							datagramsController = c;
						},
						pull,
						cancel,
					},
					new CountQueuingStrategy({ highWaterMark: 0 }),
				);

	return {
		readable,
		close() {
			terminated = true;
			releasePending();
			session.onDatagram(dropUnread);
			try {
				// A BYOB read pending at close is only answered by respond(0)
				// after close(); without it the read never settles.
				const byobRequest = (
					datagramsController as ReadableByteStreamController
				)?.byobRequest;
				datagramsController?.close();
				byobRequest?.respond(0);
			} catch {}
		},
		fail(error: unknown) {
			terminated = true;
			releasePending();
			session.onDatagram(dropUnread);
			try {
				datagramsController?.error(error);
			} catch {}
		},
	};
}

/** Presents a `WasmSession` through the W3C `WebTransport` contract. */
export class WasmWebTransport {
	/** Static: QUIC/WebTransport always supports unreliable delivery. */
	static readonly supportsReliableOnly = false;

	readonly ready: Promise<void>;
	readonly closed: Promise<WebTransportCloseInfo>;
	readonly draining: Promise<undefined>;
	readonly datagrams: WebTransportDatagramDuplexStream;
	readonly incomingBidirectionalStreams: ReadableStream<WebTransportBidirectionalStream>;
	readonly incomingUnidirectionalStreams: ReadableStream<
		ReadableStream<Uint8Array>
	>;
	readonly #session: WasmSession;
	#resolveDraining!: () => void;
	readonly #congestionControl: W3CCongestionControl;
	readonly #strictW3CErrors: boolean;
	readonly #sendGroupBytes = new Map<number, number>();
	readonly #sendScheduler = new SendScheduler();
	/** Stream readables not yet settled, each ended when the session closes. */
	readonly #liveReadables = new Set<() => void>();
	#nextSendGroupId = 1;

	constructor(
		session: WasmSession,
		options?: WasmWebTransportOptions,
		/**
		 * @internal Set by `WasmServerSession`: a server session's incoming
		 * readables end cleanly on every session end, idle timeout included, as
		 * native `ServerSession` does. The cause stays on `closed`.
		 */
		serverRole = false,
	) {
		validateW3CWrapOptions(options);
		this.#session = session;
		this.#congestionControl = session.congestionControl ?? "default";
		// `?.`, not a default parameter: `null` means no options, as on native.
		this.#strictW3CErrors = options?.strictW3CErrors === true;
		const datagramsReadableType: W3CDatagramsReadableType =
			options?.datagramsReadableType ?? "default";

		this.ready = session.ready;
		this.draining = new Promise<undefined>((resolve) => {
			this.#resolveDraining = () => resolve(undefined);
		});

		const endReadables = () => {
			const live = [...this.#liveReadables];
			this.#liveReadables.clear();
			for (const end of live) end();
		};
		session.closed.then(endReadables, endReadables);
		this.closed = session.closed
			.then((info) => ({
				closeCode: info.code,
				reason: info.reason,
			}))
			.catch((err) => {
				throw this.#mapError(err);
			});

		const datagrams = createDatagramReadable(session, datagramsReadableType);
		const self = this;
		const defaultPolicy: SendPolicy = { groupId: 0, sendOrder: 0 };
		const dWritable = createDatagramWritable(this, defaultPolicy);

		this.datagrams = {
			readable: datagrams.readable,
			writable: dWritable,
			createWritable(options?: {
				sendGroup?: unknown | null;
				sendOrder?: number;
			}) {
				const policy = self._resolveSendPolicy(options);
				return createDatagramWritable(self, policy);
			},
			get maxDatagramSize() {
				return session.maxDatagramSize;
			},
		};

		let bidiController!: ReadableStreamDefaultController<WebTransportBidirectionalStream>;
		let uniController!: ReadableStreamDefaultController<
			ReadableStream<Uint8Array>
		>;
		let bidiPullPending = false;
		let uniPullPending = false;
		const pendingBidi: WasmStream[] = [];
		const pendingUni: WasmStream[] = [];
		const deliverBidi = () => {
			if (!bidiPullPending || pendingBidi.length === 0) return;
			const stream = pendingBidi.shift();
			if (!stream) return;
			bidiPullPending = false;
			try {
				bidiController.enqueue(
					toBidi(stream, this.#strictW3CErrors, this.#liveReadables),
				);
			} catch {
				stream.stop(0);
				stream.reset(0);
			}
		};
		const deliverUni = () => {
			if (!uniPullPending || pendingUni.length === 0) return;
			const stream = pendingUni.shift();
			if (!stream) return;
			uniPullPending = false;
			try {
				uniController.enqueue(
					streamReadable(stream, this.#strictW3CErrors, this.#liveReadables),
				);
			} catch {
				stream.stop(0);
			}
		};

		let incomingStarted = false;
		const startIncoming = () => {
			if (incomingStarted) return;
			incomingStarted = true;
			session.onIncomingStream((stream) => {
				if (stream.bidi) {
					pendingBidi.push(stream);
					deliverBidi();
				} else {
					pendingUni.push(stream);
					deliverUni();
				}
			});
		};

		this.incomingBidirectionalStreams =
			new ReadableStream<WebTransportBidirectionalStream>(
				{
					start(c) {
						bidiController = c;
					},
					pull() {
						bidiPullPending = true;
						startIncoming();
						deliverBidi();
					},
					cancel() {
						for (const stream of pendingBidi) {
							stream.stop(0);
							stream.reset(0);
						}
						pendingBidi.length = 0;
					},
				},
				new CountQueuingStrategy({ highWaterMark: 0 }),
			);

		this.incomingUnidirectionalStreams = new ReadableStream<
			ReadableStream<Uint8Array>
		>(
			{
				start(c) {
					uniController = c;
				},
				pull() {
					uniPullPending = true;
					startIncoming();
					deliverUni();
				},
				cancel() {
					for (const stream of pendingUni) stream.stop(0);
					pendingUni.length = 0;
				},
			},
			new CountQueuingStrategy({ highWaterMark: 0 }),
		);

		this.closed
			.then((info) => {
				datagrams.close();
				for (const stream of pendingBidi) {
					stream.stop(0);
					stream.reset(0);
				}
				pendingBidi.length = 0;
				for (const stream of pendingUni) stream.stop(0);
				pendingUni.length = 0;
				// W3C cleanup algorithm: a clean close closes the incoming readables,
				// an abrupt end (idle timeout) errors them. The datagram readable
				// keeps closing cleanly either way, and a server session closes
				// the incoming readables too.
				if (!serverRole && isIdleTimeoutReason(info.reason)) {
					const idle = createW3CMappedError(
						E_SESSION_IDLE_TIMEOUT,
						info.reason ?? E_SESSION_IDLE_TIMEOUT,
						this.#strictW3CErrors,
					);
					try {
						bidiController.error(idle);
					} catch {}
					try {
						uniController.error(idle);
					} catch {}
					return;
				}
				try {
					bidiController.close();
				} catch {}
				try {
					uniController.close();
				} catch {}
			})
			.catch((error: unknown) => {
				const err = this.#mapError(error);
				datagrams.fail(err);
				try {
					bidiController.error(err);
				} catch {}
				try {
					uniController.error(err);
				} catch {}
			});
		// The peer's WT_DRAIN_SESSION is the real wire signal. The close-based
		// resolution stays as a fallback so a peer that never drains cannot
		// leave a consumer awaiting `draining` forever.
		session.draining.then(this.#resolveDraining, this.#resolveDraining);
		this.closed.then(this.#resolveDraining, this.#resolveDraining);
	}

	/** The congestion control the session's endpoint was created with. */
	get congestionControl(): W3CCongestionControl {
		return this.#congestionControl;
	}

	createSendGroup(): WasmWebTransportSendGroup {
		return WasmWebTransportSendGroup._create(this, this.#nextSendGroupId++);
	}

	/** @internal */
	_resolveSendPolicy(options?: {
		sendOrder?: number;
		sendGroup?: unknown | null;
	}): SendPolicy {
		const sendOrder = webIdlLongLong(options?.sendOrder);
		let groupId = 0;
		if (options?.sendGroup != null) {
			if (!(options.sendGroup instanceof WasmWebTransportSendGroup)) {
				throw new DOMException(
					"sendGroup belongs to another transport",
					"InvalidStateError",
				);
			}
			if (options.sendGroup._getTransport() !== this) {
				throw new DOMException(
					"sendGroup belongs to another transport",
					"InvalidStateError",
				);
			}
			groupId = options.sendGroup._getId();
		}
		return { groupId, sendOrder };
	}

	/** @internal */
	_recordSendGroupBytes(groupId: number, bytes: number): void {
		this.#sendGroupBytes.set(
			groupId,
			(this.#sendGroupBytes.get(groupId) ?? 0) + bytes,
		);
	}

	/** @internal */
	_getSendGroupStats(id: number): {
		bytesSent?: number;
		bytesAcknowledged?: number;
	} {
		return { bytesSent: this.#sendGroupBytes.get(id) ?? 0 };
	}

	/** @internal */
	async _sendDatagramWithPolicy(
		source: Uint8Array,
		policy: SendPolicy,
	): Promise<void> {
		// Outside the try: a non-BufferSource is a TypeError, not a session error.
		const chunk = toUint8Array(source);
		try {
			await this.#sendScheduler.enqueue(policy, async () => {
				// W3C: a datagram larger than maxDatagramSize is discarded and
				// the write resolves, so the writable stays usable.
				if (chunk.byteLength > this.#session.maxDatagramSize) return;
				await this.#session.sendDatagram(chunk);
				this._recordSendGroupBytes(policy.groupId, chunk.byteLength);
			});
		} catch (error) {
			// Backend errors reach the app through the W3C facade, so they carry
			// the same browser-style names strict native clients see (E_QUEUE_FULL
			// under send pressure becomes QuotaExceededError).
			throw this.#mapError(error);
		}
	}

	close(info?: WebTransportCloseInfo): void {
		validateCloseInfo(info, this.#strictW3CErrors, "closeCode");
		this.#resolveDraining();
		this.#session.close({ code: info?.closeCode, reason: info?.reason });
	}

	/**
	 * W3C WebTransportConnectionStats subset backed by quinn Connection::stats.
	 */
	async getStats(): Promise<WasmConnectionStats> {
		return this.#session.connectionStats();
	}

	async createBidirectionalStream(
		options?: StreamOpenOptions,
	): Promise<WebTransportBidirectionalStream> {
		const policy = this._resolveSendPolicy(options);
		const stream = await openStreamWithWait(
			() => this.#session.createBidirectionalStream(),
			() => this.#session._retryStreamOpen(true),
			options,
			this.#session.backpressureTimeoutMs,
			() => this.#session.isClosingOrClosed,
			this.#strictW3CErrors,
		).catch((error: unknown) => {
			throw this.#mapError(error);
		});
		return toBidi(
			stream,
			this.#strictW3CErrors,
			this.#liveReadables,
			this.#sendScheduler,
			policy,
			(bytes) => this._recordSendGroupBytes(policy.groupId, bytes),
		);
	}

	async createUnidirectionalStream(
		options?: StreamOpenOptions,
	): Promise<WritableStream<Uint8Array>> {
		const policy = this._resolveSendPolicy(options);
		const stream = await openStreamWithWait(
			() => this.#session.createUnidirectionalStream(),
			() => this.#session._retryStreamOpen(false),
			options,
			this.#session.backpressureTimeoutMs,
			() => this.#session.isClosingOrClosed,
			this.#strictW3CErrors,
		).catch((error: unknown) => {
			throw this.#mapError(error);
		});
		return streamWritable(
			stream,
			this.#strictW3CErrors,
			this.#sendScheduler,
			policy,
			(bytes) => this._recordSendGroupBytes(policy.groupId, bytes),
		);
	}

	#mapError(error: unknown): WebTransportError {
		if (error instanceof WebTransportError) {
			return withW3CBrowserName(
				error,
				this.#strictW3CErrors,
			) as WebTransportError;
		}
		return createW3CMappedError(
			E_SESSION_CLOSED,
			error instanceof Error ? error.message : String(error),
			this.#strictW3CErrors,
		);
	}
}

function createDatagramWritable(
	wt: WasmWebTransport,
	policy: SendPolicy,
): WritableStream<Uint8Array> {
	return new WritableStream<Uint8Array>({
		async write(chunk) {
			await wt._sendDatagramWithPolicy(chunk, policy);
		},
	});
}

/**
 * Validate the options of `new WasmWebTransport(session, options)` without
 * building a facade: the same rule the constructor applies, so a connect-time
 * option (`congestionControl`, `allowPooling`, `requireUnreliable`,
 * `serverCertificateHashes`) is refused here as it is there. Pass those to
 * `connectWasm`, which validates them.
 *
 * @experimental Wasm engine internals; may change in a 1.x minor (docs/SPEC.md, "Experimental surfaces").
 */
export function validateWasmWebTransportOptions(
	options?: WasmWebTransportOptions,
): void {
	validateW3CWrapOptions(options);
}
