//! Client-side secondary (multi-session) pending CONNECT response parsing.

use super::*;

impl WtEndpoint {
    pub(super) fn parse_pending_client_connect(
        &mut self,
        h: ConnectionHandle,
        stream_id: StreamId,
    ) {
        let Some(&conn_id) = self.handle_to_id.get(&h) else {
            return;
        };
        loop {
            let hdr = match self
                .sessions
                .get(&h)
                .and_then(|s| s.pending_client_connects.get(&stream_id))
            {
                Some(pending) => decode_frame_header(&pending.rx),
                None => return,
            };
            let (header, total, ftype) = match hdr {
                FrameHdr::Ready {
                    header,
                    total,
                    ftype,
                } => (header, total, ftype),
                FrameHdr::Incomplete => return,
                FrameHdr::TooLarge => {
                    self.close_conn_protocol_error(h, H3_EXCESSIVE_LOAD, b"H3 frame too large");
                    return;
                }
            };
            if ftype != h3::frame::HEADERS {
                self.sessions
                    .get_mut(&h)
                    .and_then(|s| s.pending_client_connects.get_mut(&stream_id))
                    .map(|pending| pending.rx.drain(..total));
                continue;
            }
            let decode_result = match self.sessions.get(&h).and_then(|s| {
                s.pending_client_connects
                    .get(&stream_id)
                    .map(|p| h3::decode_field_section(&p.rx[header..total], &s.qpack_decoder))
            }) {
                Some(res) => res,
                None => return,
            };
            let Some(headers) =
                self.finish_connect_header_decode(h, Some(stream_id), decode_result)
            else {
                return;
            };
            self.sessions
                .get_mut(&h)
                .and_then(|s| s.pending_client_connects.get_mut(&stream_id))
                .map(|pending| pending.rx.drain(..total));
            let status: Option<u16> = headers
                .iter()
                .find(|(k, _)| k == ":status")
                .and_then(|(_, v)| v.parse().ok());
            match classify_connect_status(status) {
                ConnectStatusKind::Success => {
                    // Whatever followed the 200 in the same flight (a close
                    // capsule, say) belongs to the session now.
                    if let Some(s) = self.sessions.get_mut(&h) {
                        if let Some(pending) = s.pending_client_connects.remove(&stream_id) {
                            if !pending.rx.is_empty() {
                                s.extra_rx.insert(stream_id, pending.rx);
                            }
                        }
                        s.extra_sessions.insert(stream_id);
                    }
                    // Before the capsules that trailed the 2xx are processed.
                    self.on_session_established(h, stream_id);
                    self.push_event(WtEvent::SessionEstablished {
                        conn: conn_id,
                        session_id: u64::from(stream_id),
                    });
                    self.parse_extra_connect_capsules(h, stream_id);
                    return;
                }
                ConnectStatusKind::Interim => {}
                ConnectStatusKind::Failure => {
                    self.sessions
                        .get_mut(&h)
                        .map(|s| s.pending_client_connects.remove(&stream_id));
                    if let Some(conn) = self.conns.get_mut(&h) {
                        let _ = conn.send_stream(stream_id).reset(VarInt::from_u32(0));
                        let _ = conn.recv_stream(stream_id).stop(VarInt::from_u32(0));
                    }
                    let detail = match status {
                        Some(status) => format!(
                            "E_SESSION_CLOSED: WebTransport CONNECT rejected with status {status}"
                        ),
                        None => {
                            "E_SESSION_CLOSED: WebTransport CONNECT response had no valid status"
                                .to_string()
                        }
                    };
                    self.push_session_closed(
                        conn_id,
                        u64::from(stream_id),
                        0,
                        String::new(),
                        detail,
                    );
                    return;
                }
            }
        }
    }
}
