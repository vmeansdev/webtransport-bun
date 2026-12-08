import type { Duplex } from "node:stream";
import { toUint8Array } from "../buffer-source.js";
import {
	E_SESSION_CLOSED,
	E_STREAM_RESET,
	extractStreamErrorCode,
	peerStreamErrorCode,
	unwrapNativeVoid,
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
import {
	type Resettable,
	type StopSendable,
	WT_RESET,
	WT_STOP_SENDING,
} from "../streams.js";
import type { ErrorCode } from "../types.js";
import type { NativeBidiStreamHandle } from "./addon-types.js";
import { toWebTransportError } from "./error-helpers.js";
import type { WebTransportBidirectionalStream } from "./types-session.js";

/** @internal */
export function attachServerBidiControls(
	duplex: Duplex,
	stream: {
		readable: ReadableStream<Uint8Array>;
		writable: WritableStream<Uint8Array>;
	},
): WebTransportBidirectionalStream {
	const withControls = stream as WebTransportBidirectionalStream;
	const reset = (duplex as unknown as Partial<Resettable>)[WT_RESET];
	if (typeof reset === "function") {
		withControls[WT_RESET] = (code?: number) => reset.call(duplex, code);
	}
	const stopSending = (duplex as unknown as Partial<StopSendable>)[
		WT_STOP_SENDING
	];
	if (typeof stopSending === "function") {
		withControls[WT_STOP_SENDING] = (code?: number) =>
			stopSending.call(duplex, code);
	}
	return withControls;
}

/** @internal */
export type ServerIncomingStreamResource = {
	dispose(): void;
	/** The session ended: release the handle; the readable errors with
	 * E_SESSION_CLOSED instead of closing as if the peer had finished. */
	endWithSession(): void;
	reset(code?: number): void;
	stopSending(code?: number): void;
};

/** @internal */
export class ServerIncomingBidiResource
	implements ServerIncomingStreamResource
{
	handle: NativeBidiStreamHandle | null;
	disposed = false;
	/** Set when the session ended before this stream finished by itself. */
	sessionEnded = false;
	readableDone = false;
	writableDone = false;
	/** True once the W3C readable began reading the handle (its first direct
	 * pull, or its read-group feeder starting) — a sink cannot open after that. */
	didRead = false;
	private writableStream: WritableStream<Uint8Array> | null = null;
	readonly onDisposed: (resource: ServerIncomingStreamResource) => void;

	constructor(
		nativeStream: NativeBidiStreamHandle,
		onDisposed: (resource: ServerIncomingStreamResource) => void,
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
			this.readableDone = true;
			this.release(true);
			return toWebTransportError(err);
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
		this.stopSending(extractStreamErrorCode(reason));
		this.maybeRelease();
	}

	async write(chunk: Uint8Array): Promise<void> {
		const current = this.handle;
		if (!current || this.disposed) {
			throw new WebTransportError(E_SESSION_CLOSED as ErrorCode);
		}
		try {
			unwrapNativeVoid(await current.write(Buffer.from(toUint8Array(chunk))));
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
		try {
			this.handle?.reset?.(extractStreamErrorCode(reason));
		} catch {
			// Session teardown may already have closed the stream.
		}
		this.maybeRelease();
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
export function createServerIncomingBidiWebStreams(
	nativeStream: NativeBidiStreamHandle,
	onDisposed: (resource: ServerIncomingStreamResource) => void,
): {
	resource: ServerIncomingStreamResource;
	stream: WebTransportBidirectionalStream;
} {
	const resource = new ServerIncomingBidiResource(nativeStream, onDisposed);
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
export function attachServerBidiResourceControls(
	stream: {
		readable: ReadableStream<Uint8Array>;
		writable: WritableStream<Uint8Array>;
	},
	resource: ServerIncomingStreamResource,
): WebTransportBidirectionalStream {
	const withControls = stream as WebTransportBidirectionalStream;
	withControls[WT_RESET] = (code?: number) => resource.reset(code);
	withControls[WT_STOP_SENDING] = (code?: number) => resource.stopSending(code);
	(
		withControls as unknown as {
			openReadSink(opts?: StreamSinkOptionsType): StreamSinkHandleType;
		}
	).openReadSink = (opts?: StreamSinkOptionsType) =>
		(resource as ServerIncomingBidiResource).openReadSink(opts);
	return withControls;
}
