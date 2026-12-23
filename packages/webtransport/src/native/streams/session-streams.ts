import type { Duplex, Readable, Writable } from "node:stream";
import { activityOf, type StreamActivity } from "../../shared/stream-idle.js";
import {
	disposeHandle,
	type NativeDisposable,
	type SessionEndable,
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

	/** @internal `idle` learns of every stream handed out, and of its end. */
	constructor(private readonly idle?: StreamRegistry) {}

	/** `nativeHandle` is the stream's native handle, disposed at the session's
	 * end (see {@link end}); held weakly too. */
	track<T extends SessionEndable & (Duplex | Writable | Readable)>(
		stream: T,
		nativeHandle?: NativeDisposable,
	): T {
		if (this.#ended) {
			stream[WT_SESSION_END]();
			disposeHandle(nativeHandle);
			return stream;
		}
		const ref = this.#live.add(stream);
		const handleRef = nativeHandle && this.#handles.add(nativeHandle);
		const activity = activityOf(stream);
		stream.once("close", () => {
			this.#live.delete(ref);
			// It released its handle in _destroy.
			if (handleRef) this.#handles.delete(handleRef);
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
	 * End every live stream, and dispose every tracked native handle still
	 * alive once the streams that read on to their end did: each one owns the
	 * connection, so a stream the application keeps would otherwise keep the
	 * connection and its UDP socket until garbage collection. The addon
	 * releases a handle only when nothing it drops can reach the wire.
	 */
	end(): void {
		if (this.#ended) return;
		this.#ended = true;
		const live = [...this.#live];
		this.#live.clear();
		const drains: Promise<void>[] = [];
		for (const ref of live) {
			const drained = ref.deref()?.[WT_SESSION_END]();
			if (drained) drains.push(drained);
		}
		// Held through the drains: collecting one would end it.
		const handles = [...this.#handles].map((ref) => ref.deref());
		this.#handles.clear();
		const dispose = () => handles.forEach(disposeHandle);
		if (drains.length > 0) void Promise.allSettled(drains).then(dispose);
		else dispose();
	}
}

/** @internal Where a session records the streams it hands out (`streamsIdle`). */
export type StreamRegistry = {
	add(activity: StreamActivity, owner?: object): void;
	delete(activity: StreamActivity): void;
};
