import { isSessionCloseError, toWebTransportError } from "../error-helpers.js";
import { disposeHandle, type StreamRegistry } from "./stream-common.js";
import type { ServerStreamResource } from "./web-streams-server-resource.js";

/**
 * Tells the accept loop that its session ended for its streams. `onEnd`
 * runs the callback synchronously when the session ends (at once if it
 * already has), so a write made in the same tick as `close()` fails.
 *
 * @internal
 */
export type SessionEndSignal = { onEnd(fn: () => void): void };

/** @internal */
export type ServerIncomingStreamLoopOptions<TStream> = {
	accept: () => Promise<any>;
	/** Releases a stream accepted after the consumer already cancelled. */
	discardAccepted: (nativeStream: any) => void;
	wrap: (
		nativeStream: any,
		onDisposed: (resource: ServerStreamResource) => void,
	) => { resource: ServerStreamResource; stream: TStream };
	isClosed: () => boolean;
	/** Ends the accepted streams when the session ends. */
	ended?: SessionEndSignal;
	/** Learns of every stream handed to the application, and of its end. */
	idle?: StreamRegistry;
};

/** @internal */
export function createServerIncomingStreamLoop<TStream>(
	options: ServerIncomingStreamLoopOptions<TStream>,
): ReadableStream<TStream> {
	const { accept, discardAccepted, wrap, isClosed, ended, idle } = options;
	let cancelled = false;
	const activeStreams = new Set<ServerStreamResource>();
	const removeActiveStream = (resource: ServerStreamResource) => {
		activeStreams.delete(resource);
		idle?.delete(resource.activity);
	};
	const endActiveStreams = () => {
		for (const stream of activeStreams) stream.endWithSession();
		activeStreams.clear();
	};
	ended?.onEnd(endActiveStreams);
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
				if (isClosed()) {
					// The session can end after native accepts the stream and before
					// this continuation runs, whether or not the consumer cancelled in
					// the meantime.
					disposeHandle(nativeStream);
					endActiveStreams();
					if (!cancelled) controller.close();
					return;
				}
				if (cancelled) {
					if (nativeStream) discardAccepted(nativeStream);
					return;
				}
				if (!nativeStream) {
					controller.close();
					return;
				}
				const direct = wrap(nativeStream, removeActiveStream);
				activeStreams.add(direct.resource);
				idle?.add(direct.resource.activity);
				controller.enqueue(direct.stream);
			} catch (err) {
				if (cancelled) return;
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
