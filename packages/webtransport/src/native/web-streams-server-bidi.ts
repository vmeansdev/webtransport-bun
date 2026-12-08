import { toUint8Array } from "../buffer-source.js";
import {
	checkStreamErrorCode,
	E_SESSION_CLOSED,
	isPeerStreamReset,
	teardownStreamErrorCode,
	unwrapNativeVoid,
	WebTransportError,
} from "../errors.js";
import type { NativeReadableOwner } from "../native-readable.js";
import { createIncomingReadable } from "../read-group.js";
import {
	openReadSinkOnNativeHandle,
	type SinkCapableNativeHandle,
	type StreamSinkHandle as StreamSinkHandleType,
	type StreamSinkOptions as StreamSinkOptionsType,
} from "../sink.js";
import { type Resettable, WT_RESET, WT_STOP_SENDING } from "../streams.js";
import type { ErrorCode } from "../types.js";
import type {
	NativeBidiStreamHandle,
	NativeSendStreamHandle,
} from "./addon-types.js";
import { toWebTransportError } from "./error-helpers.js";
import type { WebTransportBidirectionalStream } from "./types-session.js";
import { createServerIncomingStreamLoop } from "./web-streams-server-accept.js";

/** @internal */
export type ServerStreamResource = {
	dispose(): void;
	/** The session ended: release the handle; the readable errors with
	 * E_SESSION_CLOSED instead of closing as if the peer had finished. */
	endWithSession(): void;
	reset(code?: number): void;
	stopSending(code?: number): void;
};

/**
 * A native server stream as a W3C pair with independent halves: an accepted
 * or opened bidi stream, or (with the readable already done) the send half of
 * an opened unidirectional stream.
 *
 * @internal
 */
export class ServerBidiResource implements ServerStreamResource {
	handle: NativeBidiStreamHandle | null;
	disposed = false;
	/** Set when the session ended before this stream finished by itself. */
	sessionEnded = false;
	/** The read failure (the session ending) that ended both halves; later
	 * writes fail with it. A peer reset ends the readable alone. */
	terminalError: WebTransportError | null = null;
	readableDone = false;
	writableDone = false;
	/** True once the W3C readable began reading the handle (its first direct
	 * pull, or its read-group feeder starting) — a sink cannot open after that. */
	didRead = false;
	private writableStream: WritableStream<Uint8Array> | null = null;
	readonly onDisposed: (resource: ServerStreamResource) => void;

	constructor(
		nativeStream: NativeBidiStreamHandle,
		onDisposed: (resource: ServerStreamResource) => void,
	) {
		this.handle = nativeStream;
		this.onDisposed = onDisposed;
	}

	getWritable(): WritableStream<Uint8Array> {
		this.writableStream ??= new WritableStream<Uint8Array>(this);
		return this.writableStream;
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
				try {
					current.reset?.(code);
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

	reset(code?: number): void {
		this.release(true, checkStreamErrorCode(code));
	}

	stopSending(code?: number): void {
		const stopCode = checkStreamErrorCode(code);
		try {
			this.handle?.stopSending?.(stopCode);
		} catch {
			// Session teardown may already have closed the stream.
		}
	}

	/** The readable half's view of this resource (see native-readable.ts). */
	readonly readOwner: NativeReadableOwner = {
		current: () => (this.disposed ? null : this.handle),
		releasedError: () =>
			this.sessionEnded
				? new WebTransportError(E_SESSION_CLOSED as ErrorCode)
				: undefined,
		onRead: () => {
			this.didRead = true;
		},
		onEnd: () => {
			this.readableDone = true;
			this.maybeRelease();
		},
		onError: (err) => {
			const mapped = toWebTransportError(err);
			this.readableDone = true;
			if (isPeerStreamReset(err)) {
				this.maybeRelease();
				return mapped;
			}
			this.terminalError ??= mapped;
			this.release(true);
			return mapped;
		},
		onCancel: (reason) => this.cancel(reason),
	};

	/** See BidiStream.openReadSink — same contract on the W3C wrapper. */
	openReadSink(opts?: StreamSinkOptionsType): StreamSinkHandleType {
		const current = this.handle;
		if (!current || this.disposed) throw new Error("E_STREAM_RESET");
		if (this.didRead) throw new Error("E_SINK_READ_ACTIVE");
		return openReadSinkOnNativeHandle(
			current as unknown as SinkCapableNativeHandle,
			opts,
		);
	}

	cancel(reason: unknown): void {
		if (this.disposed) return;
		this.readableDone = true;
		// W3C half-close: canceling the readable stops only the peer's sending
		// half. The writable half must stay usable for a response.
		const { code, error } = teardownStreamErrorCode(reason);
		this.stopSending(code);
		this.maybeRelease();
		if (error) throw error;
	}

	async write(chunk: Uint8Array): Promise<void> {
		const current = this.handle;
		if (!current || this.disposed) {
			throw (
				this.terminalError ??
				new WebTransportError(E_SESSION_CLOSED as ErrorCode)
			);
		}
		// A non-BufferSource throws before anything is sent; the QUIC stream
		// stays as it was, as on wasm (the web writable is errored either way).
		const bytes = toUint8Array(chunk);
		try {
			unwrapNativeVoid(await current.write(Buffer.from(bytes)));
		} catch (err) {
			this.writableDone = true;
			try {
				current.reset?.(0);
			} catch {
				// Session teardown may already have closed the stream.
			}
			this.maybeRelease();
			throw toWebTransportError(err);
		}
	}

	async close(): Promise<void> {
		const current = this.handle;
		if (!current || this.disposed) {
			throw new WebTransportError(E_SESSION_CLOSED as ErrorCode);
		}
		try {
			const finish = current.finishWait ?? current.finish;
			if (finish) unwrapNativeVoid((await finish.call(current)) ?? null);
			this.writableDone = true;
			this.maybeRelease();
		} catch (err) {
			this.writableDone = true;
			try {
				current.reset?.(0);
			} catch {
				// Session teardown may already have closed the stream.
			}
			this.maybeRelease();
			throw toWebTransportError(err);
		}
	}

	abort(reason: unknown): void {
		if (this.disposed) return;
		this.writableDone = true;
		// W3C half-close: aborting the writable resets only our sending half;
		// the readable half keeps delivering peer data.
		const { code, error } = teardownStreamErrorCode(reason);
		try {
			this.handle?.reset?.(code);
		} catch {
			// Session teardown may already have closed the stream.
		}
		this.maybeRelease();
		if (error) throw error;
	}

	private maybeRelease(): void {
		if (this.readableDone && this.writableDone) this.release(false);
	}
}

/**
 * Keep the writable half allocation lazy for read-only consumers. The W3C
 * surface still exposes the same stable writable stream once it is requested,
 * but high-volume receive paths no longer allocate a sink they never use.
 */
/** @internal */
export function createServerBidiWebStreams(
	nativeStream: NativeBidiStreamHandle,
	onDisposed: (resource: ServerStreamResource) => void,
): {
	resource: ServerStreamResource;
	stream: WebTransportBidirectionalStream;
} {
	const resource = new ServerBidiResource(nativeStream, onDisposed);
	const readable = createIncomingReadable(nativeStream, resource.readOwner);
	const stream = {
		readable,
		get writable(): WritableStream<Uint8Array> {
			return resource.getWritable();
		},
	} as WebTransportBidirectionalStream;
	return {
		resource,
		stream: attachServerBidiResourceControls(stream, resource),
	};
}

/** @internal */
export function createServerSendWebStream(
	nativeStream: NativeSendStreamHandle,
	onDisposed: (resource: ServerStreamResource) => void,
): { resource: ServerStreamResource; writable: WritableStream<Uint8Array> } {
	const resource = new ServerBidiResource(
		nativeStream as NativeBidiStreamHandle,
		onDisposed,
	);
	resource.readableDone = true;
	const writable = resource.getWritable() as WritableStream<Uint8Array> &
		Partial<Resettable>;
	writable[WT_RESET] = (code?: number) => resource.reset(code);
	return { resource, writable };
}

/** @internal */
export function attachServerBidiResourceControls(
	stream: {
		readable: ReadableStream<Uint8Array>;
		writable: WritableStream<Uint8Array>;
	},
	resource: ServerStreamResource,
): WebTransportBidirectionalStream {
	const withControls = stream as WebTransportBidirectionalStream;
	withControls[WT_RESET] = (code?: number) => resource.reset(code);
	withControls[WT_STOP_SENDING] = (code?: number) => resource.stopSending(code);
	(
		withControls as unknown as {
			openReadSink(opts?: StreamSinkOptionsType): StreamSinkHandleType;
		}
	).openReadSink = (opts?: StreamSinkOptionsType) =>
		(resource as ServerBidiResource).openReadSink(opts);
	return withControls;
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
	return createServerIncomingStreamLoop({
		accept: () => nativeHandle.acceptBidiStream(),
		discardAccepted: (nativeStream) => {
			nativeStream?.stopSending?.(0);
			nativeStream?.reset?.(0);
			nativeStream?.dispose?.();
		},
		wrap: createServerBidiWebStreams,
		isClosed,
		closedPromise,
	});
}
