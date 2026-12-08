import type { WasmSessionEvents } from "../backend-wasm.js";
import type { WasmTransportManager } from "./manager.js";
import { PENDING_SESSION_ID, sessionKey } from "./reservations.js";
import { WasmStream } from "./stream.js";

export function buildManagerSessionEvents(
	mgr: WasmTransportManager,
): WasmSessionEvents {
	const events: WasmSessionEvents = {
		onEstablished: (conn, sessionId) => {
			const pendingKey = sessionKey(conn, PENDING_SESSION_ID);
			const pending = mgr.sessions.get(pendingKey);
			if (pending) {
				mgr.sessions.delete(pendingKey);
				pending._bindSessionId(sessionId);
				mgr.sessions.set(sessionKey(conn, sessionId), pending);
				pending._markEstablished();
				mgr.emitLog("session_established", {
					conn,
					sessionId: sessionId.toString(),
				});
				return;
			}
			const s = mgr.ensureSession(conn, sessionId);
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
			const reservation = mgr._adoptHostReservation(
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
				mgr._recordDatagramDropped();
				return;
			}
			const session = mgr.sessions.get(sessionKey(conn, sessionId));
			if (!session) {
				reservation.release();
				return;
			}
			// A refused datagram releases its own reservation and is counted
			// by the session; there is nothing left to clean up here.
			session._pushDatagram(data, reservation);
		},
		onClosed: (conn, code, detail) => {
			const matching = [...mgr.sessions.values()].filter(
				(s) => s.conn === conn,
			);
			mgr.emitLog("session_closed", {
				conn,
				code,
				sessionCount: matching.length,
				detail: detail || undefined,
			});
			for (const s of matching) {
				s._markClosed({ code, reason: detail || undefined }, detail);
				mgr.sessions.delete(sessionKey(s.conn, s.sessionId));
			}
			mgr._releaseConnectionHostReservations(conn);
			for (const [handle, ws] of mgr.streams) {
				if (ws.conn === conn) {
					try {
						ws._closeFromConnection(code);
					} catch (err) {
						mgr.onCallbackError?.(err);
					}
					mgr.streams.delete(handle);
					mgr.streamSessionIds.delete(handle);
				}
			}
			mgr.liveClientConns.delete(conn);
			if (mgr.releaseWhenIdle && mgr.liveClientConns.size === 0) {
				// Not inline: this runs inside the endpoint's event dispatch.
				queueMicrotask(() => {
					if (mgr.liveClientConns.size === 0) mgr.close().catch(() => {});
				});
			}
		},
		onSessionDraining: (conn, sessionId) => {
			mgr.emitLog("session_draining", {
				conn,
				sessionId: sessionId.toString(),
			});
			mgr.sessions.get(sessionKey(conn, sessionId))?._markDraining();
		},
		onSessionClosed: (conn, sessionId, code, reason, detail) => {
			const key = sessionKey(conn, sessionId);
			const s = mgr.sessions.get(key);
			mgr.emitLog("session_closed", {
				conn,
				sessionId: sessionId.toString(),
				code,
				reason: reason || undefined,
				detail: detail || undefined,
			});
			if (s) {
				s._markClosed({ code, reason: reason || detail || undefined }, detail);
				mgr.sessions.delete(key);
			} else {
				// Secondary CONNECT failed/timed out before establish.
				mgr.failedPendingOpens.set(key, detail);
			}
			mgr._releaseSessionHostReservations(conn, sessionId);
			for (const [handle, owner] of [...mgr.streamSessionIds]) {
				if (owner.conn !== conn || owner.sessionId !== sessionId) continue;
				const ws = mgr.streams.get(handle);
				if (ws) {
					try {
						ws._closeFromConnection(code);
					} catch (err) {
						mgr.onCallbackError?.(err);
					}
					mgr.streams.delete(handle);
				}
				mgr.streamSessionIds.delete(handle);
			}
		},
		onStreamOpened: (conn, sessionId, stream, bidi) => {
			const s = mgr.ensureSession(conn, sessionId);
			const ws = new WasmStream(mgr, conn, stream, bidi, true);
			mgr.streams.set(stream, ws);
			mgr.streamSessionIds.set(stream, { conn, sessionId });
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
			const reservation = mgr._adoptHostReservation(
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
				mgr.streams.get(stream)?._failInboundPressure();
				return;
			}
			const target = mgr.streams.get(stream);
			if (target) target._pushData(data, fin, reservation);
			else reservation?.release();
		},
		onStreamReset: (_conn, stream, code) => {
			mgr.streams.get(stream)?._pushReset(code);
		},
		onStreamStopped: (_conn, stream, code) => {
			// Send half rejected by the peer; reads (if bidi) continue.
			mgr.streams.get(stream)?._pushStopped(code);
		},
	};
	return events;
}
