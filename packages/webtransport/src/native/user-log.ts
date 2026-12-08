import type { NativeLogEvent } from "./addon-types.js";
import { SUPPRESS_LOG_CALLBACK_WARN } from "./error-helpers.js";
import type { LogEvent } from "./types-limits.js";

/**
 * Call an application's log callback without letting it throw into the
 * library: a failing callback is reported once per call on the console
 * (unless `WEBTRANSPORT_SUPPRESS_LOG_CALLBACK_WARN=1`) and otherwise ignored.
 */
export function callUserLog(
	log: (event: LogEvent) => void,
	event: LogEvent,
): void {
	try {
		log(event);
	} catch (err) {
		if (!SUPPRESS_LOG_CALLBACK_WARN) {
			const msg = err instanceof Error ? err.message : String(err);
			console.warn(`[webtransport] log callback failed: ${msg}`);
		}
	}
}

/** @internal Native log batches to {@link LogEvent}s, each through {@link callUserLog}. */
export function nativeLogForwarder(
	log: (event: LogEvent) => void,
): (events: NativeLogEvent[]) => void {
	return (events) => {
		for (const le of events) {
			callUserLog(log, {
				level: le.level ?? "info",
				msg: le.msg ?? "",
				sessionId: le.sessionId,
				peerIp: le.peerIp,
				peerPort: le.peerPort,
			});
		}
	};
}
