import { E_BACKPRESSURE_TIMEOUT } from "../../shared/errors.js";
import {
	IdleStreamWarning,
	isStreamCapRefusal,
	type StreamActivity,
} from "../../shared/stream-idle.js";
import { callUserLog, type LogEvent } from "../../shared/user-log.js";

/** What a native session needs to watch its streams for idleness. */
export type SessionIdleOptions = {
	/** `limits.streamIdleWarningMs`; 0 turns the metric and the warning off. */
	thresholdMs: number;
	/**
	 * `maxStreamsPerSessionBidi + maxStreamsPerSessionUni`: the addon reports
	 * one `streamsActive` for both kinds, so a native session counts as at
	 * its cap once that total reaches the sum (docs/SPEC.md, "Idle streams").
	 */
	streamCap: number;
	/** The session's `log` callback; without one there is no warning. */
	log?: (event: LogEvent) => void;
	/** Name the session and its peer in the warning. */
	debug: boolean;
};

/** The {@link SessionIdleOptions} of a session with these merged limits. */
export function sessionIdleOptions(
	limits: {
		streamIdleWarningMs?: number;
		maxStreamsPerSessionBidi: number;
		maxStreamsPerSessionUni: number;
	},
	log: ((event: LogEvent) => void) | undefined,
	debug: boolean,
): SessionIdleOptions {
	return {
		thresholdMs: limits.streamIdleWarningMs ?? 0,
		streamCap: limits.maxStreamsPerSessionBidi + limits.maxStreamsPerSessionUni,
		log,
		debug,
	};
}

/** The parts of the addon's session handle the watch reads. */
type IdleSessionHandle = {
	readonly id: string;
	readonly peerIp: string;
	readonly peerPort: number;
	metricsSnapshot(): { streamsActive: number };
};

type WatchedOwner = { activity: StreamActivity; ref: WeakRef<object> };

/**
 * A native session's streams as the application holds them, for
 * `streamsIdle` and the idle-stream warning. Node streams and server-opened
 * W3C streams count while alive. The server holds accepted W3C streams
 * until they or their session end.
 */
export class SessionIdleStreams {
	readonly #entries = new Map<StreamActivity, WeakRef<object> | null>();
	#collected?: FinalizationRegistry<WatchedOwner>;
	readonly #thresholdMs: number;
	readonly #streamCap: number;
	readonly #warning: IdleStreamWarning | null = null;
	#ended = false;

	constructor(
		private readonly handle: IdleSessionHandle,
		options?: SessionIdleOptions,
	) {
		this.#thresholdMs = options?.thresholdMs ?? 0;
		this.#streamCap = options?.streamCap ?? 0;
		const log = options?.log;
		if (log && this.#thresholdMs > 0) {
			const debug = options?.debug === true;
			this.#warning = new IdleStreamWarning(
				this.#thresholdMs,
				() => this.count(),
				(msg) =>
					callUserLog(log, { level: "warn", msg, ...this.#fields(debug) }),
			);
		}
	}

	/**
	 * The stream `activity` belongs to was handed to the application. With
	 * `owner` the stream is held weakly. When it takes the session to its
	 * stream cap the warning may fire.
	 */
	add(activity: StreamActivity, owner?: object): void {
		activity.touch();
		if (this.#ended || this.#thresholdMs === 0) return;
		this.delete(activity);
		let ref: WeakRef<object> | null = null;
		if (owner) {
			ref = new WeakRef(owner);
			this.#ownerFinalizer.register(owner, { activity, ref }, ref);
		}
		this.#entries.set(activity, ref);
		if (
			this.#warning?.armed &&
			this.handle.metricsSnapshot().streamsActive >= this.#streamCap
		) {
			this.#warning.capReached();
		}
	}

	/** The stream ended. */
	delete(activity: StreamActivity): void {
		const ref = this.#entries.get(activity);
		if (ref) this.#collected?.unregister(ref);
		this.#entries.delete(activity);
	}

	/**
	 * `opening`, warning if it fails for want of a stream: refused, or timed
	 * out waiting for one.
	 */
	async reportRefusals<T>(opening: Promise<T>): Promise<T> {
		try {
			return await opening;
		} catch (err) {
			const { code } = err as { code?: unknown };
			if (isStreamCapRefusal(err) || code === E_BACKPRESSURE_TIMEOUT)
				this.#warning?.capReached();
			throw err;
		}
	}

	/** Active streams the application has not used for the threshold. */
	count(): number {
		if (this.#thresholdMs === 0) return 0;
		const now = performance.now();
		let idle = 0;
		for (const [activity, owner] of this.#entries) {
			if (owner && owner.deref() === undefined) {
				this.delete(activity);
			} else if (activity.idle(now, this.#thresholdMs)) {
				idle += 1;
			}
		}
		return idle;
	}

	/** The session ended: nothing is active any more. */
	end(): void {
		this.#ended = true;
		for (const activity of this.#entries.keys()) this.delete(activity);
	}

	get #ownerFinalizer(): FinalizationRegistry<WatchedOwner> {
		const entries = this.#entries;
		this.#collected ??= new FinalizationRegistry(({ activity, ref }) => {
			// A later registration of the same activity has its own token.
			if (entries.get(activity) === ref) entries.delete(activity);
		});
		return this.#collected;
	}

	#fields(debug: boolean): Partial<LogEvent> {
		if (!debug) return {};
		const { id, peerIp, peerPort } = this.handle;
		return { sessionId: id, peerIp, peerPort };
	}
}
