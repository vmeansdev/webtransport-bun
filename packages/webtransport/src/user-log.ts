/**
 * The application log callback both engines report through. Pure: loads no
 * addon and no `node:` module.
 */

/** Structured log event. Include sessionId, peerIp, peerPort, error code for incident diagnosis. */
export type LogEvent = {
	level: "debug" | "info" | "warn" | "error";
	msg: string;
	sessionId?: string;
	peerIp?: string;
	peerPort?: number;
};

const SUPPRESS_LOG_CALLBACK_WARN =
	typeof process !== "undefined" &&
	process.env?.WEBTRANSPORT_SUPPRESS_LOG_CALLBACK_WARN === "1";

/**
 * @internal Call an application's log callback without letting it throw into the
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
