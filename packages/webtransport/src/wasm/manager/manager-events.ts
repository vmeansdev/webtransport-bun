import type { WasmSessionEvents } from "../endpoint/endpoint.js";
import { sessionLog } from "../client/client-log.js";
import type { ManagerSessions } from "./manager-sessions.js";
import type { ManagerStreamRegistry } from "./manager-streams.js";
import {
	PENDING_SESSION_ID,
	sessionKey,
	type WasmPayloadReservation,
} from "./reservations.js";
import type { WasmSession } from "../session/session.js";

export interface ManagerEventsHost {
	readonly sessionBook: ManagerSessions;
	readonly streamRegistry: ManagerStreamRegistry;
	readonly onSession: ((session: WasmSession) => void) | null;
	readonly onCallbackError: ((err: unknown) => void) | null;
	readonly releaseWhenIdle: boolean;
	readonly reservations: {
		_adoptHostReservation(
			conn: number,
			stream: number | undefined,
			token: number,
			bytes: number,
			fin?: boolean,
			sessionId?: bigint,
		): WasmPayloadReservation | undefined;
		_releaseConnectionHostReservations(conn: number): void;
		_releaseSessionHostReservations(conn: number, sessionId: bigint): void;
	};
	close(): Promise<void>;
	emitLog(type: string, fields?: Record<string, unknown>): void;
	_recordDatagramDropped(): void;
	_reportResourceError(error: unknown): void;
}

export function buildManagerSessionEvents(
	mgr: ManagerEventsHost,
): WasmSessionEvents {
	const events: WasmSessionEvents = {
		onEstablished: (conn, sessionId) => {
			const pendingKey = sessionKey(conn, PENDING_SESSION_ID);
			const pending = mgr.sessionBook.sessions.get(pendingKey);
			if (pending) {
				mgr.sessionBook.sessions.delete(pendingKey);
				pending._bindSessionId(sessionId);
				mgr.sessionBook.sessions.set(sessionKey(conn, sessionId), pending);
				pending._markEstablished();
				mgr.emitLog("session_established", {
					conn,
					sessionId: sessionId.toString(),
				});
				return;
			}
			const s = mgr.sessionBook.ensure(conn, sessionId);
			s._markEstablished();
			mgr.emitLog("session_established", {
				conn,
				sessionId: sessionId.toString(),
			});
			mgr.onSession?.(s);
		},
		onDatagram: (conn, sessionId, data, hostToken) => {
			// Use get, not ensureSession: a datagram surfaced after the
			// session was already closed/deleted (final drain on a graceful
			// end) must NOT resurrect a zombie session no consumer holds.
			if (!hostToken) {
				mgr._reportResourceError(
					new Error("E_INTERNAL: datagram payload missing host reservation"),
				);
				return;
			}
			const reservation = mgr.reservations._adoptHostReservation(
				conn,
				undefined,
				hostToken,
				data.length,
				false,
				sessionId,
			);
			if (!reservation) {
				// Over budget: adoption already released the token and reported
				// the error. A datagram that does not fit is dropped and
				// counted; it never closes the session.
				const dropping = mgr.sessionBook.sessions.get(
					sessionKey(conn, sessionId),
				);
				if (dropping) dropping.recordDatagramDropped();
				else mgr._recordDatagramDropped();
				return;
			}
			const session = mgr.sessionBook.sessions.get(sessionKey(conn, sessionId));
			if (!session) {
				reservation.release();
				return;
			}
			// A refused datagram releases its own reservation and is counted
			// by the session; there is nothing left to clean up here.
			session._pushDatagram(data, reservation);
		},
		onClosed: (conn, code, detail) => {
			const matching = [...mgr.sessionBook.sessions.values()].filter(
				(s) => s.conn === conn,
			);
			mgr.emitLog("session_closed", {
				conn,
				code,
				sessionCount: matching.length,
				detail: detail || undefined,
			});
			for (const s of matching) {
				if (!s.isClosingOrClosed) sessionLog(s)?.sessionEnded(detail);
				s._markClosed({ code, reason: detail || undefined }, detail);
				mgr.sessionBook.sessions.delete(sessionKey(s.conn, s.sessionId));
			}
			mgr.reservations._releaseConnectionHostReservations(conn);
			for (const [handle, ws] of mgr.streamRegistry.streams) {
				if (ws.conn === conn) {
					try {
						ws._closeFromConnection();
					} catch (err) {
						mgr.onCallbackError?.(err);
					}
					mgr.streamRegistry.streams.delete(handle);
					mgr.streamRegistry.owners.delete(handle);
				}
			}
			mgr.sessionBook.liveClientConns.delete(conn);
			if (mgr.releaseWhenIdle && mgr.sessionBook.liveClientConns.size === 0) {
				// Not inline: this runs inside the endpoint's event dispatch.
				queueMicrotask(() => {
					if (mgr.sessionBook.liveClientConns.size === 0)
						mgr.close().catch(() => {});
				});
			}
		},
		onSessionDraining: (conn, sessionId) => {
			mgr.emitLog("session_draining", {
				conn,
				sessionId: sessionId.toString(),
			});
			mgr.sessionBook.sessions
				.get(sessionKey(conn, sessionId))
				?._markDraining();
		},
		onSessionClosed: (conn, sessionId, code, reason, detail) => {
			const key = sessionKey(conn, sessionId);
			const s = mgr.sessionBook.sessions.get(key);
			mgr.emitLog("session_closed", {
				conn,
				sessionId: sessionId.toString(),
				code,
				reason: reason || undefined,
				detail: detail || undefined,
			});
			if (s) {
				if (!s.isClosingOrClosed) {
					sessionLog(s)?.sessionEnded(reason || detail || undefined);
				}
				s._markClosed({ code, reason: reason || detail || undefined }, detail);
				mgr.sessionBook.sessions.delete(key);
			} else {
				// Secondary CONNECT failed/timed out before establish.
				mgr.sessionBook.failedPendingOpens.set(key, detail);
			}
			mgr.reservations._releaseSessionHostReservations(conn, sessionId);
			for (const [handle, owner] of [...mgr.streamRegistry.owners]) {
				if (owner.conn !== conn || owner.sessionId !== sessionId) continue;
				const ws = mgr.streamRegistry.streams.get(handle);
				if (ws) {
					try {
						ws._closeFromConnection();
					} catch (err) {
						mgr.onCallbackError?.(err);
					}
					mgr.streamRegistry.streams.delete(handle);
				}
				mgr.streamRegistry.owners.delete(handle);
			}
		},
		onStreamOpened: (conn, sessionId, stream, bidi) => {
			const s = mgr.sessionBook.ensure(conn, sessionId);
			const ws = mgr.streamRegistry.accept(conn, sessionId, stream, bidi, s);
			s._pushIncomingStream(ws);
		},
		onStreamData: (_conn, stream, data, fin, hostToken) => {
			// The stream releases itself from the map once BOTH halves are
			// done (see WasmStream._maybeRelease); deleting on fin here would
			// drop a later STOP_SENDING for a still-open bidi send half.
			if (!hostToken) {
				mgr._reportResourceError(
					new Error("E_INTERNAL: stream payload missing host reservation"),
				);
				return;
			}
			const reservation = mgr.reservations._adoptHostReservation(
				_conn,
				stream,
				hostToken,
				data.length,
				fin,
			);
			if (!reservation) {
				// Adoption failed (budget exhausted; _adoptHostReservation already
				// released the host token, exactly once). Fail closed like the
				// datagram path: dropping these bytes while leaving the stream
				// readable would be silent data corruption if JS/Rust accounting
				// ever drift.
				mgr.streamRegistry.streams.get(stream)?._failInboundPressure();
				return;
			}
			const target = mgr.streamRegistry.streams.get(stream);
			if (target) target._pushData(data, fin, reservation);
			else reservation?.release();
		},
		onStreamReset: (_conn, stream, code) => {
			mgr.streamRegistry.streams.get(stream)?._pushReset(code);
		},
		onStreamStopped: (_conn, stream, code) => {
			// Send half rejected by the peer; reads (if bidi) continue.
			mgr.streamRegistry.streams.get(stream)?._pushStopped(code);
		},
		onStreamFinished: (_conn, stream) => {
			mgr.streamRegistry.streams.get(stream)?._pushFinished();
		},
	};
	return events;
}
