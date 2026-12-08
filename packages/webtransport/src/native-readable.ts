/**
 * The receive half of a native stream as a WHATWG byte stream that pulls the
 * addon directly: one `pull` is one `readStreamChunk` crossing (`readBatch`
 * when the batch knob is on, `read` otherwise) and one `enqueue`.
 *
 * Every native-backed incoming readable is built here — the server's accepted
 * bidi and uni streams, and the client's created and accepted ones, which used
 * to go native handle → Node `Readable` → async iterator → web stream and paid
 * two promise layers and a Node buffer per chunk for nothing.
 *
 * The owner keeps the lifecycle: this module never resets, disposes or
 * releases anything itself; it reports EOF, errors and cancellation to the
 * owner's hooks and puts on the stream what the owner says to.
 *
 * Backpressure is the pull plus at most one chunk. With `highWaterMark: 0`
 * the addon is read while a reader waits and, after each chunk a waiting
 * reader took, once more: Bun pulls a byte stream once for several waiting
 * reads and never again after serving one, so whether another read waits is
 * learned only by reading. A chunk nobody waited for ends the loop in the
 * readable's queue and stays charged to the stream's receive budgets: the
 * addon keeps the reservation of a handle's last read until the handle's
 * next read begins, a STOP_SENDING, or its release (`ReadHold`,
 * crates/native/src/client_stream/chunk.rs). Everything after that chunk
 * stays in the transport, where QUIC flow control pushes back on the peer.
 */

import {
	type ByteController,
	closeByteStream,
	readMayBeWaiting,
} from "./byte-stream.js";
import {
	type BatchableRecvHandle,
	readStreamChunk,
} from "./stream-chunk-batch.js";

export type NativeReadableOwner = {
	/** The live handle, or null once the owner released it. A read that
	 * completes after the owner released the handle closes the stream — what
	 * the next pull would have done — so a reader already waiting settles
	 * instead of hanging; a read that completes after a cancel, or after the
	 * handle was swapped for another, is dropped. */
	current(): BatchableRecvHandle | null;
	/** Why the stream ended without a native EOF, once the owner released
	 * the handle: the session ended before the peer finished it. When set, a
	 * reader that finds the handle gone gets this error instead of a clean
	 * close, so a truncated stream is never mistaken for a complete one. */
	releasedError?(): unknown;
	/** A read is about to cross the handle: the first one marks the stream as
	 * read, so a native sink can no longer claim it (`openReadSink` throws
	 * E_SINK_READ_ACTIVE). Called before every direct read and when a group
	 * feeder starts reading. */
	onRead?: () => void;
	/** Set by a read group (read-group.ts) when it attaches the stream; the
	 * owner calls it whenever it releases the handle (dispose, reset, session
	 * close), so a stream that was attached but never read does not stay in
	 * the group's pump. */
	released?: () => void;
	/** Bytes about to be delivered (connection statistics). */
	onBytes?: (bytes: number) => void;
	/** The peer finished cleanly; called before the stream closes. */
	onEnd(): void;
	/** A read failed; release whatever the owner holds and return the error
	 * the stream should carry. */
	onError(err: unknown): unknown;
	/** The consumer cancelled the readable. */
	onCancel(reason: unknown): void;
};

/**
 * Settle a stream whose owner released the handle: error it when the owner
 * says the release cut the stream short, close it otherwise. A no-op if the
 * stream already settled by another path.
 */
export function settleReleased(
	owner: NativeReadableOwner,
	controller: ByteController,
): void {
	const err = owner.releasedError?.();
	if (err === undefined) {
		closeQuietly(controller);
		return;
	}
	try {
		controller.error(err);
	} catch {
		// Already closed or errored: the reader has its answer.
	}
}

/** Close unless the stream already settled by another path. */
export function closeQuietly(controller: ByteController): void {
	try {
		closeByteStream(controller);
	} catch {
		// Already closed or errored: the reader has its answer.
	}
}

type PullState = { cancelled: boolean };

function pullOnce(
	owner: NativeReadableOwner,
	controller: ByteController,
	state: PullState,
): Promise<void> | undefined {
	const handle = owner.current();
	if (!handle) {
		const err = owner.releasedError?.();
		if (err === undefined) closeByteStream(controller);
		else controller.error(err);
		return undefined;
	}
	owner.onRead?.();
	return readStreamChunk(handle).then(
		(value): Promise<void> | undefined => {
			if (state.cancelled) return undefined;
			const live = owner.current();
			if (live !== handle) {
				// Released while the read was in flight: settle the waiting
				// reader the way the next pull would. Swapped: not ours.
				if (live === null) settleReleased(owner, controller);
				return undefined;
			}
			// Never-reject sentinel: a string result IS an error code (see
			// unwrapNativeValue) and is never deliverable as payload.
			if (typeof value === "string") {
				controller.error(owner.onError(new Error(value)));
				return undefined;
			}
			if (value === null) {
				owner.onEnd();
				closeByteStream(controller);
				return undefined;
			}
			// A byte stream refuses an empty chunk, and a pull that enqueues
			// nothing is not re-run while the reader waits: read again instead.
			if (value.byteLength === 0) return pullOnce(owner, controller, state);
			owner.onBytes?.(value.byteLength);
			controller.enqueue(value);
			// Bun pulls a byte stream once for several waiting reads and not
			// again after serving one: keep reading while one may still wait.
			// A chunk nobody waited for stops the loop in the queue, so at most
			// one chunk is read ahead of the reader.
			if (readMayBeWaiting(controller)) {
				return pullOnce(owner, controller, state);
			}
			return undefined;
		},
		(err: unknown) => {
			if (state.cancelled) return;
			const live = owner.current();
			if (live !== handle) {
				if (live === null) settleReleased(owner, controller);
				return;
			}
			controller.error(owner.onError(err));
		},
	);
}

export function createNativeByteReadable(
	owner: NativeReadableOwner,
): ReadableStream<Uint8Array> {
	// Bun's `UnderlyingSource` type does not model `type: "bytes"` sources and
	// this package's tsconfig omits the DOM lib that defines
	// `UnderlyingByteSource`; the runtime supports it (see the datagram
	// readables), so bypass the constructor's overloads here.
	const state: PullState = { cancelled: false };
	return new ReadableStream<Uint8Array>(
		{
			type: "bytes",
			pull: (controller: ByteController) => pullOnce(owner, controller, state),
			cancel: (reason: unknown) => {
				state.cancelled = true;
				owner.onCancel(reason);
			},
		} as unknown as object,
		{ highWaterMark: 0 },
	);
}

export { type ByteController, closeByteStream };
