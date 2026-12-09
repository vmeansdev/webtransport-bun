import { createIncomingReadable } from "../recv/read-group.js";
import type {
	StreamSinkHandle as StreamSinkHandleType,
	StreamSinkOptions as StreamSinkOptionsType,
} from "../../sink/sink.js";
import { type Resettable, WT_RESET, WT_STOP_SENDING } from "./streams.js";
import type {
	NativeBidiStreamHandle,
	NativeSendStreamHandle,
} from "../addon-types.js";
import type { StreamRegistry } from "./stream-common.js";
import type { WebTransportBidirectionalStream } from "../types/types-session.js";
import {
	createServerIncomingStreamLoop,
	type SessionEndSignal,
} from "./web-streams-server-accept.js";

import {
	ServerBidiResource,
	type ServerStreamResource,
} from "./web-streams-server-resource.js";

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
	ended?: SessionEndSignal,
	wireAfter?: Promise<unknown>,
	idle?: StreamRegistry,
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
		ended,
		wireAfter,
		idle,
	});
}
