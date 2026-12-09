/**
 * Idle application streams (`limits.streamIdleWarningMs`), shared by both
 * engines: when the application last used each stream, and the one warning a
 * session gives when it reaches a stream cap while streams sit unused. Pure:
 * loads no addon and no `node:` module.
 */
import { E_LIMIT_EXCEEDED } from "./errors.js";

const activities = new WeakMap<object, StreamActivity>();

/**
 * When the application last used one stream, on the monotonic clock, and
 * whether it is waiting on the stream right now. Set when the stream is
 * handed to the application and on every operation the application drives:
 * a read asked for or served, a write, close, abort, cancel, reset, stop or
 * sink attach. Nothing the peer does counts, so a stream the peer keeps
 * writing to and the application never reads goes idle. `NaN` (never idle)
 * until the stream is handed out.
 *
 * A stream the application waits on is never idle, however long it waits: a
 * read it asked for and the stream has not answered yet (a readable's pull,
 * which a pending `read()`, `pipeTo` or `for await` makes; a Node `_read`),
 * or a read sink attached to it ({@link engage}).
 */
export class StreamActivity {
	at = Number.NaN;
	#engaged = 0;

	/** With `owner`, {@link activityOf} finds this record from the stream. */
	constructor(owner?: object) {
		if (owner) activities.set(owner, this);
	}

	touch(): void {
		this.at = performance.now();
	}

	/** The application waits on the stream until {@link disengage}. */
	engage(): void {
		this.#engaged += 1;
		this.touch();
	}

	/** What {@link engage} began has ended (a read answered, a sink closed). */
	disengage(): void {
		if (this.#engaged > 0) this.#engaged -= 1;
		this.touch();
	}

	/** Engage until the application closes `sink`. */
	attachSink<T extends { close(): Promise<void> }>(sink: T): T {
		this.engage();
		const close = sink.close.bind(sink);
		let attached = true;
		sink.close = () => {
			if (attached) {
				attached = false;
				this.disengage();
			}
			return close();
		};
		return sink;
	}

	/** Whether the application left the stream unused for `thresholdMs`. */
	idle(now: number, thresholdMs: number): boolean {
		return this.#engaged === 0 && now - this.at >= thresholdMs;
	}
}

/** The activity record a stream registered for itself, if any. */
export function activityOf(owner: object): StreamActivity | undefined {
	return activities.get(owner);
}

/** Whether `err` refused a stream open for want of a stream slot or credit. */
export function isStreamCapRefusal(err: unknown): boolean {
	if ((err as { code?: unknown } | null)?.code === E_LIMIT_EXCEEDED) {
		return true;
	}
	const message = err instanceof Error ? err.message : String(err);
	return message.includes(E_LIMIT_EXCEEDED);
}

/** The warning's text, the same on both engines. */
export function streamsIdleMessage(count: number, thresholdMs: number): string {
	const streams = count === 1 ? "1 idle stream" : `${count} idle streams`;
	return `stream limit reached with ${streams} (no application activity for ${thresholdMs} ms or more): a stream dropped without close() or cancel() keeps its slot until the stream ends or the session closes (or, for some native streams, until garbage collection)`;
}

/**
 * One session's idle-stream warning: given at most once, the first time the
 * session reaches a stream cap while at least one of its streams is idle.
 * Never from a timer.
 */
export class IdleStreamWarning {
	#fired = false;

	constructor(
		private readonly thresholdMs: number,
		private readonly countIdle: () => number,
		private readonly emit: (msg: string) => void,
	) {}

	/** False once the warning fired, or when the check is off (threshold 0). */
	get armed(): boolean {
		return !this.#fired && this.thresholdMs > 0;
	}

	/** The session reached a stream cap: warn if a stream is idle. */
	capReached(): void {
		if (!this.armed) return;
		const count = this.countIdle();
		if (count === 0) return;
		this.#fired = true;
		this.emit(streamsIdleMessage(count, this.thresholdMs));
	}
}
