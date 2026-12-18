//! WebTransport session capsule handling, establishment, and teardown.

use super::*;

impl WtEndpoint {
    pub(super) fn feed_session_capsules(
        &mut self,
        h: ConnectionHandle,
        sid: StreamId,
        payload: &[u8],
    ) {
        {
            let Some(s) = self.sessions.get_mut(&h) else {
                return;
            };
            s.capsules.entry(sid).or_default().push(payload);
        }
        loop {
            let popped = match self
                .sessions
                .get_mut(&h)
                .and_then(|s| s.capsules.get_mut(&sid))
            {
                Some(asm) => asm.next_capsule(),
                None => return,
            };
            match popped {
                Ok(Some(crate::capsule::Capsule::Close { code, reason })) => {
                    self.end_wt_session(h, sid, code, reason, String::new());
                    return;
                }
                Ok(Some(crate::capsule::Capsule::Drain)) => {
                    let first = self
                        .sessions
                        .get_mut(&h)
                        .and_then(|s| s.capsules.get_mut(&sid))
                        .is_some_and(|asm| asm.note_drain());
                    if let Some(&conn) = self.handle_to_id.get(&h).filter(|_| first) {
                        self.push_event(WtEvent::SessionDraining {
                            conn,
                            session_id: u64::from(sid),
                        });
                    }
                    continue;
                }
                Ok(Some(crate::capsule::Capsule::Flow { kind, value })) => {
                    if let Some(rec) = self
                        .sessions
                        .get_mut(&h)
                        .and_then(|s| s.recv_flow.get_mut(&sid))
                    {
                        rec.peer_sent_capsule = true;
                    }
                    let verdict = self
                        .sessions
                        .get_mut(&h)
                        .and_then(|s| s.flow.get_mut(&sid))
                        .map(|flow| flow.on_capsule(kind, value));
                    if let Some(Err(violation)) = verdict {
                        self.abort_wt_session(
                            h,
                            sid,
                            crate::wt_error::WT_FLOW_CONTROL_ERROR,
                            &format!(
                                "E_PROTOCOL: WebTransport flow control violated: {}",
                                violation.detail()
                            ),
                        );
                        return;
                    }
                    continue;
                }
                Ok(Some(crate::capsule::Capsule::PerStreamFlow)) => {
                    // We never grant per-stream credit; only a peer that runs
                    // session flow control for real can be held to that.
                    let multi_session = self.wt_max_sessions > 1
                        && self
                            .sessions
                            .get(&h)
                            .and_then(|s| s.peer_settings.as_ref())
                            .is_some_and(|peer| peer.max_sessions_d13 > 1);
                    if multi_session {
                        self.abort_wt_session(
                            h,
                            sid,
                            crate::wt_error::WT_FLOW_CONTROL_ERROR,
                            "E_PROTOCOL: WebTransport flow control violated: per-stream flow-control capsule",
                        );
                        return;
                    }
                    continue;
                }
                Ok(None) => return,
                Err(_) => {
                    self.abort_wt_session(
                        h,
                        sid,
                        H3_MESSAGE_ERROR,
                        "E_PROTOCOL: malformed WebTransport capsule",
                    );
                    return;
                }
            }
        }
    }

    /// End one session because the peer broke the protocol on it: reset our
    /// half of its CONNECT stream and stop theirs with `code`, drop whatever we
    /// had queued for it, and close the session locally. The connection and its
    /// other sessions are untouched.
    pub(super) fn abort_wt_session(
        &mut self,
        h: ConnectionHandle,
        sid: StreamId,
        code: u32,
        detail: &str,
    ) {
        if let Some(conn) = self.conns.get_mut(&h) {
            let _ = conn.send_stream(sid).reset(VarInt::from_u32(code));
            let _ = conn.recv_stream(sid).stop(VarInt::from_u32(code));
        }
        if let Some(s) = self.sessions.get_mut(&h) {
            s.pending_out.remove(&sid);
        }
        self.set_last_error(detail.to_string());
        self.end_wt_session(h, sid, code, String::new(), detail.into());
    }

    /// A session just became established (we answered its CONNECT with a 2xx,
    /// or its 2xx arrived): start tracking what the peer lets us send, and
    /// grant the peer credit when we run with more than one session.
    pub(super) fn on_session_established(&mut self, h: ConnectionHandle, sid: StreamId) {
        let local_max_sessions = self.wt_max_sessions;
        let limits = self.governor.limits();
        let Some(s) = self.sessions.get_mut(&h) else {
            return;
        };
        let initial = s
            .peer_settings
            .as_ref()
            .and_then(|peer| true_multi_session_limits(local_max_sessions, peer));
        s.flow
            .insert(sid, crate::flow_control::SendFlow::new(initial));
        if local_max_sessions > 1 {
            use crate::capsule::{FlowCapsule, flow_capsule_data_frame};
            let flow = crate::flow_control::RecvFlow::new(
                limits.max_streams_per_session_bidi as u64,
                limits.max_streams_per_session_uni as u64,
            );
            let grants = [
                (
                    FlowCapsule::MaxStreamsBidi,
                    flow.advertised(StreamKind::Bidi),
                ),
                (FlowCapsule::MaxStreamsUni, flow.advertised(StreamKind::Uni)),
                (FlowCapsule::MaxData, GRANT_MAX_DATA),
            ];
            s.recv_flow.insert(
                sid,
                RecvRecord {
                    flow,
                    peer_sent_capsule: false,
                },
            );
            for (kind, value) in grants {
                self.write_protocol(h, sid, &flow_capsule_data_frame(kind, value), false);
            }
        }
    }

    /// Retire one established WebTransport session while the QUIC connection
    /// stays up: drop it from the session registry, reset its streams with
    /// `WT_SESSION_GONE`, and emit `SessionClosed` exactly once.
    pub(super) fn end_wt_session(
        &mut self,
        h: ConnectionHandle,
        sid: StreamId,
        code: u32,
        reason: String,
        detail: String,
    ) {
        let Some(&conn) = self.handle_to_id.get(&h) else {
            return;
        };
        let live = match self.sessions.get_mut(&h) {
            Some(s) => {
                let removed = if s.primary.stream() == Some(sid) {
                    let was_live = s.primary.live_stream().is_some();
                    s.primary.close();
                    was_live
                } else {
                    s.extra_sessions.remove(&sid)
                };
                s.capsules.remove(&sid);
                s.flow.remove(&sid);
                s.recv_flow.remove(&sid);
                s.extra_rx.remove(&sid);
                s.datagrams_dropped.remove(&u64::from(sid));
                removed
            }
            None => return,
        };
        self.rate_limiter.release_session(conn, u64::from(sid));
        if !live {
            return;
        }
        self.release_connect_stream(h, sid);
        self.reset_session_streams(h, u64::from(sid));
        self.discard_unread_datagrams(h);
        self.push_session_closed(conn, u64::from(sid), code, reason, detail);
    }

    /// Release both local halves of an ended session's CONNECT stream: FIN our
    /// send half behind anything still queued, and STOP_SENDING the peer's.
    /// A bidirectional stream only returns its stream credit once both halves
    /// are done, so leaving either open makes every ended session on a pooled
    /// connection permanently consume one of the peer's stream slots.
    pub(super) fn release_connect_stream(&mut self, h: ConnectionHandle, sid: StreamId) {
        self.finish_protocol(h, sid);
        self.stop_connect_recv(h, sid);
    }

    /// Stop reading an ended session's CONNECT stream and forget its parser
    /// state. Dropping the `in_streams` entry is also what stops a server's
    /// ended CONNECT from counting as an admitted-but-unlatched request.
    pub(super) fn stop_connect_recv(&mut self, h: ConnectionHandle, sid: StreamId) {
        self.cancel_qpack_read(h, sid);
        if let Some(conn) = self.conns.get_mut(&h) {
            let _ = conn.recv_stream(sid).stop(VarInt::from_u32(0));
        }
        self.retire_in_stream(h, sid);
    }

    /// The primary CONNECT will never be answered — a non-2xx response, a peer
    /// FIN before any response, or an expired handshake deadline. The session
    /// never existed, so this fails the whole QUIC connection (emitting
    /// `ConnectionClosed`) rather than reporting a session close.
    pub(super) fn fail_session_before_establish(&mut self, h: ConnectionHandle, detail: String) {
        let Some(&id) = self.handle_to_id.get(&h) else {
            return;
        };
        let Some(s) = self.sessions.get_mut(&h) else {
            return;
        };
        if s.primary.is_closed() {
            return;
        }
        s.primary.close();
        s.extra_sessions.clear();
        if self.locally_closed.insert(h) {
            self.push_event(WtEvent::ConnectionClosed {
                conn: id,
                code: 0,
                detail,
            });
        }
        // Tear down the QUIC connection too; `reap_locally_closed` retires it
        // at the end of the public call (quinn never reports a local close).
        if let Some(c) = self.conns.get_mut(&h) {
            c.close(self.last_now, VarInt::from_u32(0), Bytes::new());
        }
        self.release_connection_budget(h);
    }
}
