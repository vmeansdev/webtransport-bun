//! Server-side HTTP/3 WebTransport Extended CONNECT request handling.

use super::*;

impl WtEndpoint {
    pub(super) fn parse_server_connect(&mut self, h: ConnectionHandle, stream_id: StreamId) {
        let Some(&id) = self.handle_to_id.get(&h) else {
            return;
        };
        loop {
            let hdr = match self
                .sessions
                .get(&h)
                .and_then(|s| s.in_streams.get(&stream_id))
            {
                Some(st) => decode_frame_header(&st.buf),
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
                // Once the CONNECT is established its DATA frames carry session
                // capsules (§6); before that a request body is not our business.
                let capsule_payload = self.sessions.get_mut(&h).and_then(|s| {
                    let is_wt = ftype == h3::frame::DATA && s.is_wt_connect(stream_id);
                    let st = s.in_streams.get_mut(&stream_id)?;
                    let payload = is_wt.then(|| st.buf[header..total].to_vec());
                    st.buf.drain(..total);
                    payload
                });
                if let Some(payload) = capsule_payload {
                    self.feed_session_capsules(h, stream_id, &payload);
                }
                continue;
            }

            let decode_result = match self.sessions.get(&h).and_then(|s| {
                s.in_streams
                    .get(&stream_id)
                    .map(|st| h3::decode_field_section(&st.buf[header..total], &s.qpack_decoder))
            }) {
                Some(res) => res,
                None => return,
            };
            let Some(headers) =
                self.finish_connect_header_decode(h, Some(stream_id), decode_result)
            else {
                return;
            };
            let (already_this, active) = match self.sessions.get_mut(&h) {
                Some(s) => {
                    if let Some(st) = s.in_streams.get_mut(&stream_id) {
                        st.buf.drain(..total);
                    }
                    (s.is_wt_connect(stream_id), s.active_wt_count())
                }
                None => return,
            };

            if !headers_are_webtransport_connect(&headers) {
                let resp = self.encode_status_for_session(h, "404");
                self.write_encoded_headers(h, stream_id, resp);
                self.finish_protocol(h, stream_id);
                continue;
            }
            if already_this {
                continue;
            }
            if active >= self.wt_max_sessions as usize {
                self.set_last_error("E_LIMIT_EXCEEDED: SETTINGS_WT_MAX_SESSIONS exceeded");
                let resp = self.encode_status_for_session(h, "429");
                self.write_encoded_headers(h, stream_id, resp);
                self.finish_protocol(h, stream_id);
                continue;
            }

            let resp = self.encode_connect_ok_for_session(h);
            self.write_encoded_headers(h, stream_id, resp);
            if let Some(s) = self.sessions.get_mut(&h) {
                if !s.established || s.connect_stream.is_none() {
                    s.connect_stream = Some(stream_id);
                    s.established = true;
                    s.connect_closed = false;
                } else {
                    s.extra_sessions.insert(stream_id);
                }
                s.connect_deadline = None;
            }
            self.handshake_reservations.remove(&h);
            // After the 2xx above: the client drops any DATA frame that
            // arrives before the response headers.
            self.on_session_established(h, stream_id);
            self.push_event(WtEvent::SessionEstablished {
                conn: id,
                session_id: u64::from(stream_id),
            });
        }
    }
}
