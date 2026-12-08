//! Public WebTransport session open, close, drain, and stream-reset operations.

use super::*;

impl WtEndpoint {
    pub fn open_wt_session(&mut self, conn_id: u32) -> i64 {
        let Some(&h) = self.id_to_handle.get(&conn_id) else {
            self.set_last_error("E_SESSION_CLOSED: unknown connection");
            return -1;
        };
        if self.is_server {
            self.set_last_error("E_UNSUPPORTED_ARGUMENT: open_wt_session is client-only");
            return -1;
        }
        let Some(session) = self.sessions.get(&h) else {
            self.set_last_error("E_SESSION_CLOSED: session missing");
            return -1;
        };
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
        let authority = session.authority.clone();
        let now = Instant::now();
        let Some(conn) = self.conns.get_mut(&h) else {
            self.set_last_error("E_SESSION_CLOSED: connection missing");
            return -1;
        };
        let Some(bidi) = conn.streams().open(Dir::Bi) else {
            self.set_last_error("E_LIMIT_EXCEEDED: stream capacity unavailable");
            return -1;
        };
        let encoded = match self.sessions.get_mut(&h).and_then(|s| {
            h3::encode_connect_request_with(&mut s.qpack_encoder, &authority, "/").ok()
        }) {
            Some(encoded) => encoded,
            None => h3::EncodedHeaders {
                headers_frame: h3::encode_connect_request(&authority, "/"),
                encoder_stream: Vec::new(),
                ric: 0,
            },
        };
        self.write_encoded_headers(h, bidi, encoded);
        if let Some(s) = self.sessions.get_mut(&h) {
            s.connect_deadline = None;
            s.pending_client_connects.insert(
                bidi,
                PendingClientConnect {
                    rx: Vec::new(),
                    deadline: Some(
                        now + std::time::Duration::from_millis(self.handshake_timeout_ms),
                    ),
                },
            );
        }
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
        let Some(&h) = self.id_to_handle.get(&conn_id) else {
            self.set_last_error("E_SESSION_CLOSED: unknown connection");
            return false;
        };
        let Some(session) = self.sessions.get(&h) else {
            self.set_last_error("E_SESSION_CLOSED: session missing");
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
        if let Some(s) = self.sessions.get_mut(&h) {
            // Nothing may be written on the CONNECT stream after the close capsule.
            s.flow.remove(&sid);
            s.recv_flow.remove(&sid);
        }
        if established {
            let frame = crate::capsule::close_data_frame(code, reason);
            self.write_protocol(h, sid, &frame, true);
            // Forget the stream now so it stops counting toward admission, but
            // leave the STOP_SENDING for when the peer has acknowledged the
            // capsule and FIN (see `connect_stop_after_fin_ack`).
            self.retire_in_stream(h, sid);
            if let Some(s) = self.sessions.get_mut(&h) {
                s.connect_stop_after_fin_ack.insert(sid);
            }
        } else if let Some(conn) = self.conns.get_mut(&h) {
            let _ = conn.send_stream(sid).reset(VarInt::from_u32(code));
            let _ = conn.recv_stream(sid).stop(VarInt::from_u32(code));
            if let Some(s) = self.sessions.get_mut(&h) {
                s.pending_out.remove(&sid);
            }
            self.retire_in_stream(h, sid);
        }
        if let Some(s) = self.sessions.get_mut(&h) {
            if is_primary {
                s.connect_closed = true;
            } else {
                s.extra_sessions.remove(&sid);
            }
            s.pending_client_connects.remove(&sid);
            s.capsules.remove(&sid);
            s.extra_rx.remove(&sid);
        }
        self.reset_session_streams(h, conn_id, session_id);
        self.push_session_closed(conn_id, session_id, code, String::new(), String::new());
        self.refresh_idle_deadline(h);
        true
    }

    /// Tell the peer this session is draining (§6): it should stop starting new
    /// streams and datagrams, but everything in flight keeps running and the
    /// session stays open until it is actually closed. Only meaningful on an
    /// established session (§3.2).
    pub fn drain_wt_session(&mut self, conn_id: u32, session_id: u64) -> bool {
        let Some(&h) = self.id_to_handle.get(&conn_id) else {
            self.set_last_error("E_SESSION_CLOSED: unknown connection");
            return false;
        };
        let Some(session) = self.sessions.get(&h) else {
            self.set_last_error("E_SESSION_CLOSED: session missing");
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
    pub(super) fn reset_session_streams(
        &mut self,
        h: ConnectionHandle,
        conn_id: u32,
        session_id: u64,
    ) {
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
            self.push_event(WtEvent::StreamReset {
                conn: conn_id,
                stream: handle,
                code: crate::wt_error::WT_SESSION_GONE,
            });
        }
    }
}
