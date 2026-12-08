import type { Readable } from "node:stream";
import {
	E_SESSION_CLOSED,
	E_STREAM_RESET,
	extractStreamErrorCode,
	peerStreamErrorCode,
	WebTransportError,
} from "../errors.js";
import type { NativeReadableOwner } from "../native-readable.js";
import {
	createIncomingReadable,
	type GroupFeedableHandle,
} from "../read-group.js";
import {
	openReadSinkOnNativeHandle,
	type SinkCapableNativeHandle,
	type StreamSinkHandle as StreamSinkHandleType,
	type StreamSinkOptions as StreamSinkOptionsType,
} from "../sink.js";
import { type StopSendable, WT_STOP_SENDING } from "../streams.js";
import type { CloseInfo, ErrorCode } from "../types.js";
import type {
	NativeBidiStreamHandle,
	NativeRecvStreamHandle,
	NativeSessionHandle,
} from "./addon-types.js";
import { isSessionCloseError, toWebTransportError } from "./error-helpers.js";
import type {
	WebTransportBidirectionalStream,
	WebTransportReceiveStream,
} from "./types-session.js";
import { endIncomingStreams } from "./web-streams-node.js";
import {
	attachServerBidiResourceControls,
	createServerIncomingBidiWebStreams,
	ServerIncomingBidiResource,
	type ServerIncomingStreamResource,
} from "./web-streams-server-bidi.js";

/** @internal */
export function attachServerRecvControls(
	readable: Readable,
	stream: ReadableStream<Uint8Array>,
): WebTransportReceiveStream {
	const withControls = stream as WebTransportReceiveStream;
	const stopSending = (readable as unknown as Partial<StopSendable>)[
		WT_STOP_SENDING
	];
	if (typeof stopSending === "function") {
		withControls[WT_STOP_SENDING] = (code?: number) =>
			stopSending.call(readable, code);
	}
	return withControls;
}

/** @internal */
export class ServerIncomingUniResource implements ServerIncomingStreamResource {
	handle: NativeRecvStreamHandle | null;
	disposed = false;
	/** Set when the session ended before this stream finished by itself. */
	sessionEnded = false;
	/** True once the W3C readable began reading the handle (its first direct
	 * pull, or its read-group feeder starting) — a sink cannot open after that. */
	didRead = false;
	readonly onDisposed: (resource: ServerIncomingStreamResource) => void;

	constructor(
		nativeStream: NativeRecvStreamHandle,
		onDisposed: (resource: ServerIncomingStreamResource) => void,
	) {
		this.handle = nativeStream;
		this.onDisposed = onDisposed;
	}

	release(abort: boolean, code = 0): void {
		if (this.disposed) return;
		this.disposed = true;
		const current = this.handle;
		this.handle = null;
		if (current) {
			if (abort) {
				try {
					current.stopSending?.(code);
				} catch {
					// Session teardown may already have closed the stream.
				}
			}
			try {
				current.dispose?.();
			} catch {
				// Resource disposal is best-effort during stream teardown.
			}
		}
		this.onDisposed(this);
		// A group-fed readable detaches from the pump and settles.
		this.readOwner.released?.();
	}

	endWithSession(): void {
		if (this.disposed) return;
		this.sessionEnded = true;
		this.release(true);
	}

	dispose(): void {
		this.release(true);
	}

	reset(code = 0): void {
		this.release(true, code);
	}

	stopSending(code = 0): void {
		try {
			this.handle?.stopSending?.(code);
		} catch {
			// Session teardown may already have closed the stream.
		}
	}

	/** The readable's view of this resource (see native-readable.ts). */
	readonly readOwner: NativeReadableOwner = {
		current: () => (this.disposed ? null : this.handle),
		releasedError: () =>
			this.sessionEnded
				? new WebTransportError(E_SESSION_CLOSED as ErrorCode)
				: undefined,
		onRead: () => {
			this.didRead = true;
		},
		onEnd: () => this.release(false),
		onError: (err) => {
			this.release(true);
			return toWebTransportError(err);
		},
		onCancel: (reason) => this.cancel(reason),
	};

	cancel(reason: unknown): void {
		this.release(true, extractStreamErrorCode(reason));
	}

	/** See RecvStream.openReadSink — same contract on the W3C wrapper. */
	openReadSink(opts?: StreamSinkOptionsType): StreamSinkHandleType {
		const current = this.handle;
		if (!current || this.disposed) throw new Error("E_STREAM_RESET");
		if (this.didRead) throw new Error("E_SINK_READ_ACTIVE");
		return openReadSinkOnNativeHandle(
			current as unknown as SinkCapableNativeHandle,
			opts,
		);
	}
}

/** @internal */
export function createServerIncomingUniWebReadable(
	nativeStream: NativeRecvStreamHandle,
	onDisposed: (resource: ServerIncomingStreamResource) => void,
): {
	resource: ServerIncomingStreamResource;
	readable: WebTransportReceiveStream;
} {
	const resource = new ServerIncomingUniResource(nativeStream, onDisposed);
	const readable = createIncomingReadable(nativeStream, resource.readOwner);
	const withControls = readable as WebTransportReceiveStream;
	withControls[WT_STOP_SENDING] = (code?: number) => resource.stopSending(code);
	(
		withControls as unknown as {
			openReadSink(opts?: StreamSinkOptionsType): StreamSinkHandleType;
		}
	).openReadSink = (opts?: StreamSinkOptionsType) =>
		resource.openReadSink(opts);
	return { resource, readable: withControls };
}

/** @internal */
export function createServerIncomingBidiStreams(
	nativeHandle: any,
	isClosed: () => boolean,
	closedPromise?: Promise<unknown>,
): ReadableStream<WebTransportBidirectionalStream> {
	// Pull-based: streams are accepted from native only as fast as the
	// consumer reads them, so a slow/stalled consumer cannot pile up
	// unbounded native handles in the queue.
	let cancelled = false;
	const activeStreams = new Set<ServerIncomingStreamResource>();
	const removeActiveStream = (resource: ServerIncomingStreamResource) =>
		activeStreams.delete(resource);
	const endActiveStreams = () => {
		for (const stream of activeStreams) stream.endWithSession();
		activeStreams.clear();
	};
	void closedPromise?.then(endActiveStreams, endActiveStreams);
	return new ReadableStream({
		async pull(controller) {
			if (cancelled) return;
			if (isClosed()) {
				endActiveStreams();
				controller.close();
				return;
			}
			try {
				const nativeStream = await nativeHandle.acceptBidiStream();
				if (cancelled) {
					nativeStream?.reset?.(0);
					return;
				}
				if (!nativeStream) {
					controller.close();
					return;
				}
				const direct = createServerIncomingBidiWebStreams(
					nativeStream,
					removeActiveStream,
				);
				activeStreams.add(direct.resource);
				controller.enqueue(direct.stream);
			} catch (err) {
				if (isClosed() || isSessionCloseError(err)) {
					endActiveStreams();
					controller.close();
					return;
				}
				controller.error(toWebTransportError(err));
			}
		},
		cancel() {
			// Only stop accepting new streams. Streams already handed to the
			// application stay owned by it and are released by their own
			// lifecycle or by session close.
			cancelled = true;
		},
	});
}

/** @internal */
export function createServerIncomingUniStreams(
	nativeHandle: any,
	isClosed: () => boolean,
	closedPromise?: Promise<unknown>,
): ReadableStream<WebTransportReceiveStream> {
	// Pull-based for the same backpressure reasons as the bidi variant.
	let cancelled = false;
	const activeStreams = new Set<ServerIncomingStreamResource>();
	const removeActiveStream = (resource: ServerIncomingStreamResource) =>
		activeStreams.delete(resource);
	const endActiveStreams = () => {
		for (const stream of activeStreams) stream.endWithSession();
		activeStreams.clear();
	};
	void closedPromise?.then(endActiveStreams, endActiveStreams);
	return new ReadableStream({
		async pull(controller) {
			if (cancelled) return;
			if (isClosed()) {
				endActiveStreams();
				controller.close();
				return;
			}
			try {
				const nativeStream = await nativeHandle.acceptUniStream();
				if (cancelled) {
					nativeStream?.stopSending?.(0);
					return;
				}
				if (!nativeStream) {
					controller.close();
					return;
				}
				const direct = createServerIncomingUniWebReadable(
					nativeStream,
					removeActiveStream,
				);
				activeStreams.add(direct.resource);
				controller.enqueue(direct.readable);
			} catch (err) {
				if (isClosed() || isSessionCloseError(err)) {
					endActiveStreams();
					controller.close();
					return;
				}
				controller.error(toWebTransportError(err));
			}
		},
		cancel() {
			// Only stop accepting new streams. Streams already handed to the
			// application stay owned by it and are released by their own
			// lifecycle or by session close.
			cancelled = true;
		},
	});
}
