import type { WasmSessionEvents } from "./endpoint-types.js";
import type { DecodedWasmEvent } from "./event-decode.js";

// INVARIANT (double-release safety): the catch blocks below release the raw
// hostToken after a throwing callback that may itself have already released the
// same token (via a manager reservation, e.g. WasmStream._deliverData). That
// second release is a safe no-op ONLY because both releases run synchronously
// within this one dispatch: Rust reuses freed token ids, and only wt_poll_event
// processing allocates new ones, so nothing can interleave and rebind the id to
// a different live reservation between the two calls. Any change that defers
// either release (queueMicrotask, await, re-entrant pump) breaks this.

export function dispatchDecodedWasmEvent(
	decoded: DecodedWasmEvent | null,
	events: WasmSessionEvents,
	releaseHostReservation?: (token: number) => boolean,
): void {
	if (!decoded) return;
	switch (decoded.type) {
		case "connected":
			events.onConnected?.(decoded.conn);
			return;
		case "session-established":
			events.onEstablished?.(decoded.conn, decoded.sessionId);
			return;
		case "datagram": {
			const callback = events.onDatagram;
			if (callback) {
				try {
					callback(
						decoded.conn,
						decoded.sessionId,
						decoded.payload,
						decoded.hostToken,
					);
				} catch (error) {
					if (decoded.hostToken) releaseHostReservation?.(decoded.hostToken);
					throw error;
				}
			} else if (decoded.hostToken) {
				releaseHostReservation?.(decoded.hostToken);
			}
			return;
		}
		case "closed":
			events.onClosed?.(decoded.conn, decoded.code, decoded.detail);
			return;
		case "session-closed":
			events.onSessionClosed?.(
				decoded.conn,
				decoded.sessionId,
				decoded.code,
				decoded.reason,
				decoded.detail,
			);
			return;
		case "session-draining":
			events.onSessionDraining?.(decoded.conn, decoded.sessionId);
			return;
		case "stream-opened":
			events.onStreamOpened?.(
				decoded.conn,
				decoded.sessionId,
				decoded.stream,
				decoded.bidi,
			);
			return;
		case "stream-data": {
			const callback = events.onStreamData;
			if (callback) {
				try {
					callback(
						decoded.conn,
						decoded.stream,
						decoded.payload,
						decoded.fin,
						decoded.hostToken,
					);
				} catch (error) {
					if (decoded.hostToken) releaseHostReservation?.(decoded.hostToken);
					throw error;
				}
			} else if (decoded.hostToken) {
				releaseHostReservation?.(decoded.hostToken);
			}
			return;
		}
		case "stream-reset":
			events.onStreamReset?.(decoded.conn, decoded.stream, decoded.code);
			return;
		case "stream-stopped":
			events.onStreamStopped?.(decoded.conn, decoded.stream, decoded.code);
			return;
		case "stream-finished":
			events.onStreamFinished?.(decoded.conn, decoded.stream);
			return;
		case "unknown":
			return;
	}
}
