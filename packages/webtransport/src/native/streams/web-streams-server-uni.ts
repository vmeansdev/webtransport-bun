import {
	checkStreamErrorCode,
	E_SESSION_CLOSED,
	teardownStreamErrorCode,
	WebTransportError,
} from "../../shared/errors.js";
import type { NativeReadableOwner } from "../recv/native-readable.js";
import { createIncomingReadable } from "../recv/read-group.js";
import {
	openReadSinkOnNativeHandle,
	type SinkCapableNativeHandle,
	type StreamSinkHandle as StreamSinkHandleType,
	type StreamSinkOptions as StreamSinkOptionsType,
} from "../../sink/sink.js";
import { StreamActivity } from "../../shared/stream-idle.js";
import { WT_STOP_SENDING } from "./streams.js";
import type { ErrorCode } from "../../shared/types.js";
import type { NativeRecvStreamHandle } from "../addon-types.js";
import { toWebTransportError } from "../error-helpers.js";
import {
	endsWithSession,
	type StreamRegistry,
	streamError,
} from "./stream-common.js";
import type { WebTransportReceiveStream } from "../types/types-session.js";
import {
	createServerIncomingStreamLoop,
	type SessionEndSignal,
} from "./web-streams-server-accept.js";
import type { ServerStreamResource } from "./web-streams-server-resource.js";

/** @internal */
export class ServerIncomingUniResource implements ServerStreamResource {
	handle: NativeRecvStreamHandle | null;
	disposed = false;
	/** Set when the session ended before this stream finished by itself. */
	sessionEnded = false;
	/** The session ended with a read waiting; see ServerBidiResource. */
	draining: { wireAfter?: Promise<unknown> } | null = null;
	/** True once the W3C readable began reading the handle (its first direct
	 * pull, or its read-group feeder starting) — a sink cannot open after that. */
	didRead = false;
	readonly activity = new StreamActivity();
	readonly onDisposed: (resource: ServerStreamResource) => void;

	constructor(
		nativeStream: NativeRecvStreamHandle,
		onDisposed: (resource: ServerStreamResource) => void,
	) {
		this.handle = nativeStream;
		this.onDisposed = onDisposed;
	}

	release(abort: boolean, code = 0, wireAfter?: Promise<unknown>): void {
		if (this.disposed) return;
		this.disposed = true;
		const current = this.handle;
		this.handle = null;
		const teardown = () => {
			if (!current) return;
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
		};
		if (wireAfter) wireAfter.then(teardown, teardown);
		else teardown();
		this.onDisposed(this);
		// A group-fed readable detaches from the pump and settles.
		this.readOwner.released?.();
	}

	endWithSession(wireAfter?: Promise<unknown>): void {
		if (this.disposed || this.sessionEnded) return;
		this.sessionEnded = true;
		if (this.readOwner.released?.()) this.draining = { wireAfter };
		else this.release(true, 0, wireAfter);
	}

	private drained(): void {
		const draining = this.draining;
		if (!draining) return;
		this.draining = null;
		this.release(true, 0, draining.wireAfter);
	}

	dispose(): void {
		if (this.draining) this.drained();
		else this.release(true);
	}

	reset(code?: number): void {
		const resetCode = checkStreamErrorCode(code);
		this.activity.touch();
		if (this.draining) this.drained();
		else this.release(true, resetCode);
	}

	stopSending(code?: number): void {
		const stopCode = checkStreamErrorCode(code);
		this.activity.touch();
		if (this.sessionEnded) return;
		try {
			this.handle?.stopSending?.(stopCode);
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
			this.activity.touch();
		},
		onBytes: () => this.activity.touch(),
		onPullStart: () => this.activity.engage(),
		onPullEnd: () => this.activity.disengage(),
		onEnd: () => {
			this.drained();
			this.release(false);
		},
		onError: (err) => {
			this.drained();
			// A read the session's end failed ends with the session, whose
			// teardown waits for the close (see ServerBidiResource.sessionGone).
			if (!endsWithSession(err)) this.release(true);
			return toWebTransportError(err);
		},
		onCancel: (reason) => this.cancel(reason),
	};

	cancel(reason: unknown): void {
		this.activity.touch();
		const { code, error } = teardownStreamErrorCode(reason);
		if (this.draining) this.drained();
		else this.release(true, code);
		if (error) throw error;
	}

	/** See RecvStream.openReadSink — same contract on the W3C wrapper. */
	openReadSink(opts?: StreamSinkOptionsType): StreamSinkHandleType {
		this.activity.touch();
		const current = this.handle;
		if (!current || this.disposed) throw streamError("E_STREAM_RESET");
		if (this.didRead) throw streamError("E_SINK_READ_ACTIVE");
		return this.activity.attachSink(
			openReadSinkOnNativeHandle(
				current as unknown as SinkCapableNativeHandle,
				opts,
			),
		);
	}
}

/** @internal */
export function createServerIncomingUniWebReadable(
	nativeStream: NativeRecvStreamHandle,
	onDisposed: (resource: ServerStreamResource) => void,
): {
	resource: ServerStreamResource;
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
export function createServerIncomingUniStreams(
	nativeHandle: any,
	isClosed: () => boolean,
	ended?: SessionEndSignal,
	wireAfter?: Promise<unknown>,
	idle?: StreamRegistry,
): ReadableStream<WebTransportReceiveStream> {
	// Pull-based for the same backpressure reasons as the bidi variant.
	return createServerIncomingStreamLoop({
		accept: () => nativeHandle.acceptUniStream(),
		discardAccepted: (nativeStream) => {
			try {
				nativeStream.stopSending?.(0);
			} finally {
				nativeStream.dispose?.();
			}
		},
		wrap: (nativeStream, onDisposed) => {
			const direct = createServerIncomingUniWebReadable(
				nativeStream,
				onDisposed,
			);
			return { resource: direct.resource, stream: direct.readable };
		},
		isClosed,
		ended,
		wireAfter,
		idle,
	});
}
