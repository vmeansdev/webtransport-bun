import type { Duplex, Readable, Writable } from "node:stream";
import { activityOf, type StreamActivity } from "../../shared/stream-idle.js";
import {
	type SessionEndable,
	WT_ENDED_WITH_SESSION,
	WT_SESSION_END,
} from "./stream-common.js";
import { WeakRefSet } from "./weak-ref-set.js";

/**
 * The Node streams a session handed out and that are still live, so the
 * session can end them all with {@link WT_SESSION_END} when it ends. Held
 * weakly: a stream the application drops must stay collectable, so its slot
 * is still released by garbage collection (`streamsAbandoned`). A stream
 * leaves the set once it closes; one handed out after the end is ended at once.
 */
export class SessionStreams {
	readonly #live = new WeakRefSet<SessionEndable>();
	// A native handle can outlive its wrapper and still needs disposal at end.
	readonly #handles = new WeakRefSet<NativeDisposable>();
	#ended = false;
	#released: Promise<unknown> | undefined;

	/** @internal `idle` learns of every stream handed out, and of its end. */
	constructor(private readonly idle?: StreamRegistry) {}

	/**
	 * `nativeHandle` is the stream's native handle, disposed once the
	 * session's connection has closed (see {@link end}); held weakly too.
	 */
	track<T extends SessionEndable & (Duplex | Writable | Readable)>(
		stream: T,
		nativeHandle?: NativeDisposable,
	): T {
		if (this.#ended) {
			stream[WT_SESSION_END]();
			if (nativeHandle) disposeHandlesAfter(this.#released, [nativeHandle]);
			return stream;
		}
		const ref = this.#live.add(stream);
		const handleRef = nativeHandle && this.#handles.add(nativeHandle);
		const activity = activityOf(stream);
		stream.once("close", () => {
			this.#live.delete(ref);
			// A stream that closed on its own released its handle in _destroy.
			if (handleRef && !stream[WT_ENDED_WITH_SESSION]())
				this.#handles.delete(handleRef);
			if (activity) this.idle?.delete(activity);
		});
		if (activity) this.idle?.add(activity, stream);
		return stream;
	}

	/** @internal Native handles held for the session's end to dispose. */
	get trackedHandleCount(): number {
		return this.#handles.size;
	}

	/**
	 * End every live stream. Once `released` settles (the session's
	 * connection has closed, so nothing a disposed handle drops can reach the
	 * wire) and every stream that reads on to its end did, dispose every
	 * tracked native handle still alive: each one owns the connection, so a
	 * stream the application keeps would otherwise keep the connection and
	 * its UDP socket until garbage collection.
	 */
	end(released?: Promise<unknown>): void {
		if (this.#ended) return;
		this.#ended = true;
		this.#released = released;
		const live = [...this.#live];
		this.#live.clear();
		const drains: unknown[] = [];
		for (const ref of live) {
			const drained = ref.deref()?.[WT_SESSION_END]();
			if (drained) drains.push(drained);
		}
		const handles = [...this.#handles];
		this.#handles.clear();
		disposeHandlesAfter(
			released && drains.length > 0
				? Promise.allSettled([released, ...drains])
				: released,
			handles,
		);
	}
}

/** @internal Where a session records the streams it hands out (`streamsIdle`). */
export type StreamRegistry = {
	add(activity: StreamActivity, owner?: object): void;
	delete(activity: StreamActivity): void;
};

/** A native stream handle as {@link SessionStreams} disposes it. */
export type NativeDisposable = { dispose?(): unknown };

/** @internal Retain live handles for disposal when the connection has closed. */
export function disposeHandlesAfter(
	released: Promise<unknown> | undefined,
	handles: (NativeDisposable | WeakRef<NativeDisposable>)[],
): void {
	if (!released || handles.length === 0) return;
	// Held from now until the connection has closed: a handle collected
	// sooner would be finalised, and an unfinished send half it let go of
	// would be finished on the still-open connection.
	const held = handles.map((entry) =>
		entry instanceof WeakRef ? entry.deref() : entry,
	);
	const dispose = () => {
		for (const handle of held) {
			try {
				handle?.dispose?.();
			} catch {
				// Disposal is best-effort once the connection is gone.
			}
		}
	};
	released.then(dispose, dispose);
}
