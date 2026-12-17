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
                Some(st) => {
                    let phase = if self.sessions[&h].is_wt_connect(stream_id) {
                        ConnectPhase::Tunnel
                    } else if st.request_headers_seen {
                        ConnectPhase::Other
                    } else {
                        ConnectPhase::Request
                    };
                    decode_connect_header(&st.buf, phase)
                }
                None => return,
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
                        st.request_headers_seen = true;
                        st.buf.drain(..total);
                    }
                    (s.is_wt_connect(stream_id), s.active_wt_count())
                }
                None => return,
            };

            if !headers_are_webtransport_connect(&headers) {
                self.write_status_headers(h, stream_id, "404");
                self.finish_protocol(h, stream_id);
                continue;
            }
            if already_this {
                continue;
            }

            // Over the per-IP handshake rate, or over the sessions one IP may
            // hold open (also `handshakesBurst`): answer 429, as native does
            // after the QUIC handshake; clients report E_RATE_LIMITED. The
            // client closes the connection. One handshake per connection: a
            // further session on it (wtMaxSessions > 1) costs no handshake but
            // does take an open-session slot, as each native session does.
            let first_connect = self.sessions.get(&h).is_some_and(|s| !s.established);
            let session_id = u64::from(stream_id);
            let admitted = if first_connect {
                self.rate_limiter
                    .check_connection(self.last_now, id, RateLimitDimension::Handshake)
            } else {
                Ok(())
            }
            .and_then(|()| self.rate_limiter.acquire_session(id, session_id));
            match admitted {
                Ok(()) => {}
                Err(err) if err.is_rate_limited() => {
                    self.set_last_error(err.to_string());
                    self.write_status_headers(h, stream_id, "429");
                    self.finish_protocol(h, stream_id);
                    continue;
                }
                Err(err) => {
                    self.close_conn_local(h, 0, b"rate limiter unavailable", err.to_string());
                    return;
                }
            }

            // Over maxSessions: close with 3992 at the CONNECT, without
            // answering it, as native refuses an over-cap session. The
            // connection's sessions share one slot.
            if !self.session_reservations.contains_key(&h) {
                match self.governor.reserve_session(id) {
                    Ok(session) => {
                        self.session_reservations.insert(h, session);
                    }
                    Err(err) => {
                        self.set_last_error(err.to_string());
                        self.close_conn_local(
                            h,
                            LIMIT_EXCEEDED_CLOSE_CODE,
                            b"E_LIMIT_EXCEEDED",
                            "E_LIMIT_EXCEEDED: maxSessions reached".into(),
                        );
                        return;
                    }
                }
            }
            if active >= self.wt_max_sessions as usize {
                self.rate_limiter.release_session(id, session_id);
                self.set_last_error("E_LIMIT_EXCEEDED: SETTINGS_WT_MAX_SESSIONS exceeded");
                self.write_status_headers(h, stream_id, "429");
                self.finish_protocol(h, stream_id);
                continue;
            }

            self.write_status_headers(h, stream_id, "200");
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
            // After the 2xx above: the client rejects any DATA frame that
            // arrives before the response headers.
            self.on_session_established(h, stream_id);
            self.push_event(WtEvent::SessionEstablished {
                conn: id,
                session_id: u64::from(stream_id),
            });
        }
    }
}
