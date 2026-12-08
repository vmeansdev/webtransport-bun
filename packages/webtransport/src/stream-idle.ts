/**
 * Idle application streams (`limits.streamIdleWarningMs`), shared by both
 * engines: when the application last used each stream. Pure: loads no addon
 * and no `node:` module.
 */

const activities = new WeakMap<object, StreamActivity>();

/**
 * When the application last used one stream, on the monotonic clock. Set when
 * the stream is handed to the application and on every operation the
 * application drives: a read asked for or served, a write, close, abort,
 * cancel, reset, stop or sink attach. Nothing the peer does counts, so a
 * stream the peer keeps writing to and the application never reads goes idle.
 * `NaN` (never idle) until the stream is handed out.
 */
export class StreamActivity {
	at = Number.NaN;

	/** With `owner`, {@link activityOf} finds this record from the stream. */
	constructor(owner?: object) {
		if (owner) activities.set(owner, this);
	}

	touch(): void {
		this.at = performance.now();
	}

	/** Whether the application left the stream unused for `thresholdMs`. */
	idle(now: number, thresholdMs: number): boolean {
		return now - this.at >= thresholdMs;
	}
}

/** The activity record a stream registered for itself, if any. */
export function activityOf(owner: object): StreamActivity | undefined {
	return activities.get(owner);
}
