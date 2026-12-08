import { callUserLog, type LogEvent } from "../user-log.js";
import type { NativeLogEvent } from "./addon-types.js";

export { callUserLog };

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
