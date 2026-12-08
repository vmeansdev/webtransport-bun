import type { WasmSessionEvents } from "./endpoint-types.js";
import type { DecodedWasmEvent } from "./event-decode.js";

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
		case "unknown":
			return;
	}
}

/**
 * The engine appends a `detail` string (varint length + UTF-8) to CLOSED and
 * SESSION_CLOSED records. A record from an older wasm artifact ends before it;
 * a missing or truncated field reads as empty.
 */
