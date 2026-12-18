//! WebTransport peer-stream session resolution, admission, and handle allocation.

use super::*;

pub(super) enum InStreamRoute {
    Control,
    QpackEncoder,
    QpackDecoder,
    ServerConnect {
        id: StreamId,
    },
    Ignore,
    WtData {
        handle: u32,
        payload: Vec<u8>,
        opened: Option<(u32, u64, u32, bool)>,
    },
    RejectWt {
        error: Cow<'static, str>,
        bidi: bool,
        /// Wire code for the RESET_STREAM / STOP_SENDING: raw 0 for a
        /// refused CONNECT request, raw WT_BUFFERED_STREAM_REJECTED for
        /// a WT stream naming no live session (§4.6), WT application
        /// code 0 for one refused over a limit, as the native server
        /// refuses it.
        code: VarInt,
    },
    FlowViolation {
        session: StreamId,
        bidi: bool,
    },
    None,
}

impl WtEndpoint {
    pub(super) fn route_wt_in_stream(
        &mut self,
        h: ConnectionHandle,
        id: StreamId,
        multi_session_peer: bool,
        finished: bool,
        now: Instant,
    ) -> InStreamRoute {
        let Some(s) = self.sessions.get_mut(&h) else {
            return InStreamRoute::None;
        };
        // Only a stream whose session id is still unread decodes it, and the
        // decoded id is checked against the live sessions before the stream
        // is borrowed mutably, so the lookup allocates nothing.
        let decoded = s
            .in_streams
            .get(&id)
            .filter(|st| st.wt_session_id.is_none())
            .and_then(|st| crate::varint::decode(&st.buf));
        let known = decoded.is_some_and(|(sid, _)| {
            s.live_connect_streams()
                .any(|connect| u64::from(connect) == sid)
        });
        let Some(st) = s.in_streams.get_mut(&id) else {
            return InStreamRoute::None;
        };
        if st.wt_session_id.is_none() {
            if let Some((sid, n)) = decoded {
                if !known {
                    st.buf.clear();
                    return InStreamRoute::RejectWt {
                        error: "E_SESSION_CLOSED: unknown WebTransport session id".into(),
                        bidi: st.is_bidi,
                        code: VarInt::from_u32(crate::wt_error::WT_BUFFERED_STREAM_REJECTED),
                    };
                }
                st.wt_session_id = Some(sid);
                st.buf.consume(n);
                let record = s.recv_flow.iter_mut().find(|(k, _)| u64::from(**k) == sid);
                if let Some((&session, rec)) = record {
                    let within = rec.flow.note_peer_opened(st.is_bidi);
                    if !within && (multi_session_peer || rec.peer_sent_capsule) {
                        st.buf.clear();
                        return InStreamRoute::FlowViolation {
                            session,
                            bidi: st.is_bidi,
                        };
                    }
                }
            } else if !finished {
                return InStreamRoute::None;
            }
        }
        let Some(session_id) = st.wt_session_id else {
            return InStreamRoute::None;
        };
        let mut opened: Option<(u32, u64, u32, bool)> = None;
        if st.handle.is_none() {
            let handle = self.next_stream;
            if i32::try_from(handle).is_err() {
                release_recv_credit(&mut s.recv_flow, session_id, st.is_bidi);
                st.buf.clear();
                return InStreamRoute::RejectWt {
                    error: "E_LIMIT_EXCEEDED: stream handle space exhausted".into(),
                    bidi: st.is_bidi,
                    code: remap_wt_app_error(0),
                };
            }
            let Some(&conn_id) = self.handle_to_id.get(&h) else {
                return InStreamRoute::None;
            };
            let stream_kind = if st.is_bidi {
                StreamKind::Bidi
            } else {
                StreamKind::Uni
            };
            if self.is_server {
                if let Err(err) =
                    self.rate_limiter
                        .check_connection(now, conn_id, RateLimitDimension::StreamOpen)
                {
                    release_recv_credit(&mut s.recv_flow, session_id, st.is_bidi);
                    st.buf.clear();
                    return InStreamRoute::RejectWt {
                        error: err.to_string().into(),
                        bidi: st.is_bidi,
                        code: remap_wt_app_error(0),
                    };
                }
            }
            let reservation = match self
                .governor
                .reserve_stream(conn_id, session_id, stream_kind)
            {
                Ok(reservation) => reservation,
                Err(err) => {
                    release_recv_credit(&mut s.recv_flow, session_id, st.is_bidi);
                    st.buf.clear();
                    return InStreamRoute::RejectWt {
                        error: err,
                        bidi: st.is_bidi,
                        code: remap_wt_app_error(0),
                    };
                }
            };
            self.next_stream += 1;
            st.handle = Some(handle);
            self.stream_index.insert(handle, (h, id));
            self.rev_index.insert((h, id), handle);
            self.stream_sessions.insert(handle, session_id);
            self.stream_reservations.insert(handle, reservation);
            // Its bytes stay in the transport, under QUIC flow control and
            // charged to no budget, until the application accepts the stream
            // and resumes it, as a native peer stream is read only once taken.
            self.paused.insert(handle);
            let counted = s.recv_flow.keys().any(|k| u64::from(*k) == session_id);
            let halves = if st.is_bidi { 0 } else { HALF_SEND };
            self.half_done
                .insert(handle, halves | if counted { STREAM_COUNTED } else { 0 });
            opened = Some((conn_id, session_id, handle, st.is_bidi));
        }
        match st.handle {
            Some(handle) => {
                let payload = st.buf.take_unread();
                InStreamRoute::WtData {
                    handle,
                    payload,
                    opened,
                }
            }
            None => InStreamRoute::None,
        }
    }
}
