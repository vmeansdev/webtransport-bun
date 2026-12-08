import { isSessionCloseError, toWebTransportError } from "./error-helpers.js";
import type { ServerIncomingStreamResource } from "./web-streams-server-bidi.js";

/** @internal */
export type ServerIncomingStreamLoopOptions<TStream> = {
	accept: () => Promise<any>;
	/** Releases a stream accepted after the consumer already cancelled. */
	discardAccepted: (nativeStream: any) => void;
	wrap: (
		nativeStream: any,
		onDisposed: (resource: ServerIncomingStreamResource) => void,
	) => { resource: ServerIncomingStreamResource; stream: TStream };
	isClosed: () => boolean;
	closedPromise?: Promise<unknown>;
};

/** @internal */
export function createServerIncomingStreamLoop<TStream>(
	options: ServerIncomingStreamLoopOptions<TStream>,
): ReadableStream<TStream> {
	const { accept, discardAccepted, wrap, isClosed, closedPromise } = options;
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
				const nativeStream = await accept();
				if (cancelled) {
					discardAccepted(nativeStream);
					return;
				}
				if (!nativeStream) {
					controller.close();
					return;
				}
				const direct = wrap(nativeStream, removeActiveStream);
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
