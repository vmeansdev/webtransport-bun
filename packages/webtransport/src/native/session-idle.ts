import type { StreamActivity } from "../stream-idle.js";

/**
 * A native session's streams as the application holds them, for
 * `streamsIdle`. Streams a session holds weakly (its Node streams) count
 * while they are alive, so one the garbage collector took is no longer
 * active (it is counted in `streamsAbandoned` instead); the W3C server forms
 * are held until they end.
 */
export class SessionIdleStreams {
	readonly #entries = new Map<StreamActivity, WeakRef<object> | null>();
	#ended = false;

	/** `limits.streamIdleWarningMs`; 0 turns the count off. */
	constructor(private readonly thresholdMs = 0) {}

	/**
	 * The stream `activity` belongs to was handed to the application. With
	 * `owner` the stream is held weakly.
	 */
	add(activity: StreamActivity, owner?: object): void {
		activity.touch();
		if (this.#ended || this.thresholdMs === 0) return;
		this.#entries.set(activity, owner ? new WeakRef(owner) : null);
	}

	/** The stream ended. */
	delete(activity: StreamActivity): void {
		this.#entries.delete(activity);
	}

	/** Active streams the application has not used for the threshold. */
	count(): number {
		if (this.thresholdMs === 0) return 0;
		const now = performance.now();
		let idle = 0;
		for (const [activity, owner] of this.#entries) {
			if (owner && owner.deref() === undefined) {
				this.#entries.delete(activity);
			} else if (activity.idle(now, this.thresholdMs)) {
				idle += 1;
			}
		}
		return idle;
	}

	/** The session ended: nothing is active any more. */
	end(): void {
		this.#ended = true;
		this.#entries.clear();
	}
}
