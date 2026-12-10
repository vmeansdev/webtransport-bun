/**
 * What both engines do when the application's `onSession` callback throws or
 * returns a rejected promise: close that one session with a fixed pair and
 * report the exception on the server only. Pure: loads no addon and no
 * `node:` module.
 */
import { E_INTERNAL, E_INVALID_ARGUMENT } from "./errors.js";
import type { LogEvent } from "./user-log.js";

/**
 * Close code and reason a session gets when `onSession` throws or rejects.
 * The reason is a stable code, never the exception text: an application's
 * error message is server-side detail and must not reach the remote peer.
 * Code 0 because no registered code fits (3993 means the server is shutting
 * down, which it is not).
 *
 * Documented in `docs/SPEC.md` ("onSession failure"); the pair is
 * wire-visible, so changing either value is a breaking change.
 */
export const ONSESSION_FAILED_CLOSE_CODE = 0;
export const ONSESSION_FAILED_CLOSE_REASON = E_INTERNAL;

/** The server's `log` event for a failed `onSession`; the only place the exception text goes. */
export function onSessionFailureEvent(
	how: "threw" | "rejected",
	err: unknown,
	peer: { sessionId: string; peerIp: string; peerPort: number },
): LogEvent {
	const detail = err instanceof Error ? err.message : String(err);
	return {
		level: "error",
		msg: `${E_INVALID_ARGUMENT}: onSession callback ${how}: ${detail}`,
		...peer,
	};
}

/**
 * Hand the event to the server's log path, or print it when the server has
 * none, so a failing callback is never swallowed silently.
 */
export function reportOnSessionFailure(
	emit: ((event: LogEvent) => void) | null,
	event: LogEvent,
): void {
	if (emit) emit(event);
	else console.error(`[webtransport] ${event.msg}`);
}
