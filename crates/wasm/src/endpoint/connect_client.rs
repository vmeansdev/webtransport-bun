//! Client-side primary CONNECT response and extra-session capsule parsing.

use super::*;

impl WtEndpoint {
    pub(super) fn parse_client_connect(&mut self, h: ConnectionHandle) {
        let Some(&id) = self.handle_to_id.get(&h) else {
            return;
        };
        loop {
            let (hdr, established, closed, connect_stream) = {
                let Some(s) = self.sessions.get(&h) else {
                    return;
                };
                (
                    decode_connect_header(
                        &s.connect_rx,
                        if s.primary.is_closed() {
                            ConnectPhase::Other
                        } else if s.primary.established() {
                            ConnectPhase::Tunnel
                        } else {
                            ConnectPhase::Response
                        },
                    ),
                    s.primary.established(),
                    s.primary.is_closed(),
                    s.primary.stream(),
                )
            };
            let (header, total, ftype) = match hdr {
                FrameHdr::Ready {
                    header,
                    total,
                    ftype,
                } => (header, total, ftype),
                FrameHdr::Incomplete => return,
                FrameHdr::Unexpected => {
                    self.close_conn_protocol_error(
                        h,
                        H3_FRAME_UNEXPECTED,
                        b"unexpected CONNECT frame",
                    );
                    return;
                }
                FrameHdr::TooLarge => {
                    self.close_conn_protocol_error(h, H3_EXCESSIVE_LOAD, b"H3 frame too large");
                    return;
                }
            };
            if ftype != h3::frame::HEADERS {
                // Post-200 DATA frames on the CONNECT stream carry session
                // capsules (§6).
                let capsule = self.sessions.get_mut(&h).and_then(|s| {
                    let payload = s
                        .primary
                        .live_stream()
                        .filter(|_| ftype == h3::frame::DATA)
                        .map(|sid| (sid, s.connect_rx[header..total].to_vec()));
                    s.connect_rx.drain(..total);
                    payload
                });
                if let Some((sid, payload)) = capsule {
                    self.feed_session_capsules(h, sid, &payload);
                }
                continue;
            }
            if closed {
                // Session already failed/closed; ignore further CONNECT frames
                // (a late 200 must not resurrect a discarded session).
                if let Some(s) = self.sessions.get_mut(&h) {
                    s.connect_rx.drain(..total);
                }
                continue;
            }
            let decode_result = self
                .sessions
                .get(&h)
                .map(|s| h3::decode_field_section(&s.connect_rx[header..total], &s.qpack_decoder));
            let Some(decode_result) = decode_result else {
                return;
            };
            let Some(headers) = self.finish_connect_header_decode(h, connect_stream, decode_result)
            else {
                return;
            };
            if let Some(s) = self.sessions.get_mut(&h) {
                s.connect_rx.drain(..total);
            }
            // Strictly parse the numeric :status (a malformed value is a bad
            // response, not an interim one).
            let status: Option<u16> = headers
                .iter()
                .find(|(k, _)| k == ":status")
                .and_then(|(_, v)| v.parse().ok());
            match classify_connect_status(status) {
                // 2xx establishes the WebTransport session.
                ConnectStatusKind::Success if !established => {
                    let session_id = connect_stream.map(u64::from).unwrap_or(0);
                    if let Some(s) = self.sessions.get_mut(&h) {
                        s.primary.establish();
                        s.connect_deadline = None; // handshake done
                    }
                    self.handshake_reservations.remove(&h);
                    if let Some(sid) = connect_stream {
                        self.on_session_established(h, sid);
                    }
                    self.push_event(WtEvent::SessionEstablished {
                        conn: id,
                        session_id,
                    });
                }
                ConnectStatusKind::Success | ConnectStatusKind::Interim => {}
                // Any other final status, or an unparseable/missing one: the
                // session will never establish. Route through the graceful-close
                // helper (exactly one Closed, QUIC torn down, FIN then a no-op).
                ConnectStatusKind::Failure if !established => {
                    let detail = connect_rejected_detail(status);
                    self.fail_session_before_establish(h, detail);
                    return;
                }
                ConnectStatusKind::Failure => {}
            }
        }
    }

    /// Client: a secondary CONNECT stream past its 200 carries only session
    /// capsules (§6). Unlike the primary and server paths this buffer exists
    /// solely for them. Unknown extension frames are skipped.
    pub(super) fn parse_extra_connect_capsules(
        &mut self,
        h: ConnectionHandle,
        stream_id: StreamId,
    ) {
        loop {
            let hdr = {
                let Some(buf) = self
                    .sessions
                    .get(&h)
                    .and_then(|s| s.extra_rx.get(&stream_id))
                else {
                    return;
                };
                decode_connect_header(buf, ConnectPhase::Tunnel)
            };
            let (header, total, ftype) = match hdr {
                FrameHdr::Ready {
                    header,
                    total,
                    ftype,
                } => (header, total, ftype),
                FrameHdr::Incomplete => return,
                FrameHdr::Unexpected => {
                    self.close_conn_protocol_error(
                        h,
                        H3_FRAME_UNEXPECTED,
                        b"unexpected CONNECT frame",
                    );
                    return;
                }
                FrameHdr::TooLarge => {
                    self.close_conn_protocol_error(h, H3_EXCESSIVE_LOAD, b"H3 frame too large");
                    return;
                }
            };
            let payload = match self
                .sessions
                .get_mut(&h)
                .and_then(|s| s.extra_rx.get_mut(&stream_id))
            {
                Some(buf) => {
                    let payload = (ftype == h3::frame::DATA).then(|| buf[header..total].to_vec());
                    buf.drain(..total);
                    payload
                }
                None => return,
            };
            if let Some(payload) = payload {
                self.feed_session_capsules(h, stream_id, &payload);
            }
        }
    }
}
