//! Public WebTransport session open, close, drain, and stream-reset operations.

use super::*;

/// The HTTP/3 session state of the connection `conn_id` names, with its
/// handle. A registered id always has its session: `connect` and `ingress`
/// register the id and insert the session together, and `cleanup_connection`
/// removes both. It borrows only these two maps, so the caller can still reach
/// the connection.
fn session_of<'a>(
    ids: &HashMap<u32, ConnectionHandle>,
    sessions: &'a mut HashMap<ConnectionHandle, Session>,
    conn_id: u32,
) -> Option<(ConnectionHandle, &'a mut Session)> {
    let h = *ids.get(&conn_id)?;
    sessions.get_mut(&h).map(|s| (h, s))
}

impl WtEndpoint {
    pub fn open_wt_session(&mut self, conn_id: u32) -> i64 {
        let Some((h, session)) = session_of(&self.id_to_handle, &mut self.sessions, conn_id) else {
            self.set_last_error("E_SESSION_CLOSED: unknown connection");
            return -1;
        };
        if self.is_server {
            self.set_last_error("E_UNSUPPORTED_ARGUMENT: open_wt_session is client-only");
            return -1;
        }
        if !session.established {
            self.set_last_error("E_SESSION_CLOSED: primary session not established");
            return -1;
        }
        let Some(peer) = session.peer_settings.as_ref() else {
            self.set_last_error("E_HANDSHAKE_TIMEOUT: peer SETTINGS not yet received");
            return -1;
        };
        let peer_max = peer.max_sessions_any().max(1);
        if session.active_wt_count() as u64 >= peer_max {
            self.set_last_error("E_LIMIT_EXCEEDED: SETTINGS_WT_MAX_SESSIONS exceeded");
            return -1;
        }
        let now = Instant::now();
        let Some(conn) = self.conns.get_mut(&h) else {
            self.set_last_error("E_SESSION_CLOSED: connection missing");
            return -1;
        };
        let Some(bidi) = conn.streams().open(Dir::Bi) else {
            self.set_last_error("E_LIMIT_EXCEEDED: stream capacity unavailable");
            return -1;
        };
        let encoded = match h3::encode_connect_request_with(
            &mut session.qpack_encoder,
            &session.authority,
            "/",
        ) {
            Ok(encoded) => encoded,
            Err(_) => h3::EncodedHeaders {
                headers_frame: h3::encode_connect_request(&session.authority, "/"),
                encoder_stream: Vec::new(),
                ric: 0,
            },
        };
        session.connect_deadline = None;
        session.pending_client_connects.insert(
            bidi,
            PendingClientConnect {
                rx: Vec::new(),
                deadline: Some(now + std::time::Duration::from_millis(self.handshake_timeout_ms)),
            },
        );
        self.write_encoded_headers(h, bidi, encoded);
        i64::try_from(u64::from(bidi)).unwrap_or(-1)
    }

    /// Close one WebTransport session (§6). An established session is closed by
    /// writing a `WT_CLOSE_SESSION` capsule and FINning the CONNECT stream — the
    /// QUIC connection stays up, so sibling sessions on it keep running. The
    /// capsule is buffered before the FIN and we never issue a CONNECTION_CLOSE
    /// here, so nothing can preempt it on the wire. `closed` settles locally off
    /// the `SessionClosed` event; delivery of the capsule is never awaited.
    pub fn close_wt_session(
        &mut self,
        conn_id: u32,
        session_id: u64,
        code: u32,
        reason: &[u8],
    ) -> bool {
        let Some((h, session)) = session_of(&self.id_to_handle, &mut self.sessions, conn_id) else {
            self.set_last_error("E_SESSION_CLOSED: unknown connection");
            return false;
        };
        let Some(sid) = session.resolve_closable_session(session_id) else {
            self.set_last_error("E_SESSION_CLOSED: unknown WebTransport session id");
            return false;
        };
        let is_primary = session.connect_stream == Some(sid);
        // §3.2: capsules may only be written once the session is established.
        // A CONNECT still awaiting its 2xx is aborted with RESET_STREAM instead.
        let established = if is_primary {
            session.established && !session.connect_closed
        } else {
            session.extra_sessions.contains(&sid)
        };
        // Nothing may be written on the CONNECT stream after the close capsule.
        session.flow.remove(&sid);
        session.recv_flow.remove(&sid);
        if is_primary {
            session.connect_closed = true;
        } else {
            session.extra_sessions.remove(&sid);
        }
        session.pending_client_connects.remove(&sid);
        session.capsules.remove(&sid);
        session.extra_rx.remove(&sid);
        session.datagrams_dropped.remove(&u64::from(sid));
        if established {
            // Leave the STOP_SENDING for when the peer has acknowledged the
            // capsule and FIN (see `connect_stop_after_fin_ack`).
            session.connect_stop_after_fin_ack.insert(sid);
            let frame = crate::capsule::close_data_frame(code, reason);
            self.write_protocol(h, sid, &frame, true);
        } else {
            // An aborted CONNECT has nothing left to send.
            session.pending_out.remove(&sid);
            if let Some(conn) = self.conns.get_mut(&h) {
                let _ = conn.send_stream(sid).reset(VarInt::from_u32(code));
                let _ = conn.recv_stream(sid).stop(VarInt::from_u32(code));
            }
        }
        // Forget the CONNECT stream so it stops counting toward admission.
        self.retire_in_stream(h, sid);
        self.reset_session_streams(h, session_id);
        self.push_session_closed(conn_id, session_id, code, String::new(), String::new());
        self.refresh_idle_deadline(h);
        true
    }

    /// Tell the peer this session is draining (§6): it should stop starting new
    /// streams and datagrams, but everything in flight keeps running and the
    /// session stays open until it is actually closed. Only meaningful on an
    /// established session (§3.2).
    pub fn drain_wt_session(&mut self, conn_id: u32, session_id: u64) -> bool {
        let Some((h, session)) = session_of(&self.id_to_handle, &mut self.sessions, conn_id) else {
            self.set_last_error("E_SESSION_CLOSED: unknown connection");
            return false;
        };
        let Some(sid) = session.resolve_closable_session(session_id) else {
            self.set_last_error("E_SESSION_CLOSED: unknown WebTransport session id");
            return false;
        };
        let established = if session.connect_stream == Some(sid) {
            session.established && !session.connect_closed
        } else {
            session.extra_sessions.contains(&sid)
        };
        if !established {
            self.set_last_error("E_SESSION_CLOSED: session not established");
            return false;
        }
        if !self.conns.contains_key(&h) {
            self.set_last_error("E_SESSION_CLOSED: connection missing");
            return false;
        }
        let frame = crate::capsule::drain_data_frame();
        self.write_protocol(h, sid, &frame, false);
        true
    }

    /// Reset every WT stream demuxed to a terminated session with
    /// `WT_SESSION_GONE` (§6). The code is written raw: §4.4's application-code
    /// remap covers application-chosen codes, not this fixed protocol one.
    /// No stream event is emitted: the `SessionClosed` that follows tells the
    /// host the streams ended with their session.
    pub(super) fn reset_session_streams(&mut self, h: ConnectionHandle, session_id: u64) {
        let session_streams: Vec<(u32, StreamId)> = self
            .stream_index
            .iter()
            .filter(|(handle, &(sh, _))| {
                sh == h && self.stream_sessions.get(handle) == Some(&session_id)
            })
            .map(|(handle, &(_, quic_sid))| (*handle, quic_sid))
            .collect();
        let gone = VarInt::from_u32(crate::wt_error::WT_SESSION_GONE);
        for (handle, quic_sid) in session_streams {
            if let Some(conn) = self.conns.get_mut(&h) {
                // A unidirectional stream has one half, owned by whichever side
                // opened it. Reaching for the half that does not exist is an
                // assertion failure inside quinn-proto, not a recoverable error,
                // so ask only for the halves this stream actually has.
                let opened_locally = quic_sid.initiator() == conn.side();
                let bidi = quic_sid.dir() == Dir::Bi;
                if bidi || opened_locally {
                    let _ = conn.send_stream(quic_sid).reset(gone);
                    if let Some(s) = self.sessions.get_mut(&h) {
                        s.pending_out.remove(&quic_sid);
                    }
                }
                if bidi || !opened_locally {
                    let _ = conn.recv_stream(quic_sid).stop(gone);
                }
            }
            if let Some(s) = self.sessions.get_mut(&h) {
                s.self_bidi.remove(&quic_sid);
                s.in_streams.remove(&quic_sid);
            }
            self.paused.remove(&handle);
            self.half_done.remove(&handle);
            self.stream_reservations.remove(&handle);
            self.index_remove(handle);
        }
    }
}
