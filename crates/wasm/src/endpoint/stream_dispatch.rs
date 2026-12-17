//! Peer-accepted stream classification, dispatch, and rejection.

use super::stream_dispatch_wt::InStreamRoute;
use super::*;

impl WtEndpoint {
    /// Classify and process bytes on a peer-accepted stream.
    pub(super) fn process_in_stream(
        &mut self,
        h: ConnectionHandle,
        id: StreamId,
        data: &[u8],
        finished: bool,
        now: Instant,
    ) {
        let mut wt_context: Option<bool> = None;
        let mut route = 'route: {
            let Some(s) = self.sessions.get_mut(&h) else {
                return;
            };
            // The O(streams) count is read only by the admission of a request
            // stream (bidi, HEADERS or not yet typed, not yet admitted); any
            // other stream skips it on every packet.
            let unlatched_connects = if s.in_streams.get(&id).is_some_and(|st| {
                st.is_bidi
                    && !st.connect_admitted
                    && st.kind.is_none_or(|k| k == h3::frame::HEADERS)
            }) {
                count_unlatched_connect_streams(s)
            } else {
                0
            };
            let active_wt = s.active_wt_count();
            let connect_cap = self.wt_max_sessions.max(1) as usize;
            let multi_session_peer = self.wt_max_sessions > 1
                && s.peer_settings
                    .as_ref()
                    .is_some_and(|peer| peer.max_sessions_d13 > 1);
            let Some(st) = s.in_streams.get_mut(&id) else {
                return;
            };
            st.buf.extend_from_slice(data);
            if st.kind.is_none() {
                if let Some((k, n)) = crate::varint::decode(&st.buf) {
                    if self.is_server && st.is_bidi && k != h3::frame::WT_BIDI {
                        // This is an HTTP request, even when it opens with
                        // GREASE. Type zero here is DATA, not a uni control
                        // stream. Reject before admission can mask the error.
                        if ConnectPhase::Request.forbids(k) {
                            self.close_conn_protocol_error(
                                h,
                                H3_FRAME_UNEXPECTED,
                                b"unexpected request frame",
                            );
                            return;
                        }
                        st.kind = Some(h3::frame::HEADERS);
                    } else {
                        st.kind = Some(k);
                        if !(k == h3::frame::HEADERS && st.is_bidi) {
                            st.buf.consume(n);
                        }
                    }
                } else {
                    return;
                }
            }
            match st.kind {
                Some(kind) => match classify_peer_stream_kind(kind, st.is_bidi) {
                    PeerStreamClass::Control => {
                        let drained = std::mem::take(&mut st.buf);
                        s.control_rx.extend_from_slice(&drained);
                        InStreamRoute::Control
                    }
                    PeerStreamClass::ServerConnect => {
                        if !st.connect_admitted {
                            let occupied = unlatched_connects + active_wt;
                            if occupied >= connect_cap {
                                st.buf.clear();
                                break 'route InStreamRoute::RejectWt {
                                    error: "E_LIMIT_EXCEEDED: unlatched CONNECT admission cap"
                                        .into(),
                                    bidi: true,
                                    code: VarInt::from_u32(0),
                                };
                            }
                            st.connect_admitted = true;
                        }
                        if st.buf.len() > MAX_H3_FRAME_SIZE as usize {
                            st.buf.clear();
                            break 'route InStreamRoute::RejectWt {
                                error: "E_LIMIT_EXCEEDED: CONNECT request buffer exceeded".into(),
                                bidi: true,
                                code: VarInt::from_u32(0),
                            };
                        }
                        InStreamRoute::ServerConnect { id }
                    }
                    PeerStreamClass::QpackEncoder => {
                        let drained = std::mem::take(&mut st.buf);
                        s.qpack_encoder_rx.extend_from_slice(&drained);
                        InStreamRoute::QpackEncoder
                    }
                    PeerStreamClass::QpackDecoder => {
                        let drained = std::mem::take(&mut st.buf);
                        s.qpack_decoder_rx.extend_from_slice(&drained);
                        InStreamRoute::QpackDecoder
                    }
                    PeerStreamClass::WebTransport => {
                        wt_context = Some(multi_session_peer);
                        InStreamRoute::None
                    }
                    PeerStreamClass::Ignore => {
                        st.buf.clear();
                        InStreamRoute::Ignore
                    }
                },
                None => InStreamRoute::None,
            }
        };

        if let Some(multi_session_peer) = wt_context {
            route = self.route_wt_in_stream(h, id, multi_session_peer, finished, now);
        }

        match route {
            InStreamRoute::Control => self.parse_control(h),
            InStreamRoute::QpackEncoder => {
                self.parse_qpack_encoder(h);
                self.retry_blocked_connects(h);
            }
            InStreamRoute::QpackDecoder => {
                self.parse_qpack_decoder(h);
            }
            InStreamRoute::ServerConnect { id } => self.parse_server_connect(h, id),
            InStreamRoute::WtData {
                handle,
                payload,
                opened,
            } => {
                if let Some((conn, session_id, stream, bidi)) = opened {
                    self.push_event(WtEvent::StreamOpened {
                        conn,
                        session_id,
                        stream,
                        bidi,
                    });
                }
                if should_emit_stream_payload(payload.is_empty(), finished) {
                    let Some(&conn) = self.handle_to_id.get(&h) else {
                        return;
                    };
                    self.push_event(WtEvent::StreamData {
                        conn,
                        stream: handle,
                        fin: finished,
                        data: payload,
                    });
                }
            }
            InStreamRoute::RejectWt { error, bidi, code } => {
                self.set_last_error(error);
                self.reject_in_stream(h, id, bidi, code);
            }
            InStreamRoute::FlowViolation { session, bidi } => {
                self.reject_in_stream(
                    h,
                    id,
                    bidi,
                    VarInt::from_u32(crate::wt_error::WT_BUFFERED_STREAM_REJECTED),
                );
                self.abort_wt_session(
                    h,
                    session,
                    crate::wt_error::WT_FLOW_CONTROL_ERROR,
                    "E_PROTOCOL: WebTransport flow control violated: stream limit exceeded",
                );
            }
            InStreamRoute::Ignore | InStreamRoute::None => {}
        }
    }

    /// Refuse a peer stream: stop its receive half, reset our send half when it
    /// has one, and forget it.
    pub(super) fn reject_in_stream(
        &mut self,
        h: ConnectionHandle,
        id: StreamId,
        bidi: bool,
        code: VarInt,
    ) {
        if self
            .sessions
            .get(&h)
            .and_then(|s| s.in_streams.get(&id))
            .is_some_and(|st| st.kind == Some(h3::frame::HEADERS) && st.is_bidi)
        {
            self.cancel_qpack_read(h, id);
        }
        if let Some(conn) = self.conns.get_mut(&h) {
            let _ = conn.recv_stream(id).stop(code);
            if should_reset_send_on_wt_reject(bidi) {
                let _ = conn.send_stream(id).reset(code);
            }
        }
        self.retire_in_stream(h, id);
    }
}
