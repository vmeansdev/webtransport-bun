//! H3 protocol stream writing/flushing and control/QPACK stream parsing.

use super::*;

impl WtEndpoint {
    pub(super) fn write_protocol(
        &mut self,
        h: ConnectionHandle,
        sid: StreamId,
        bytes: &[u8],
        fin: bool,
    ) {
        let queued = self
            .sessions
            .get(&h)
            .is_some_and(|s| s.pending_out.contains_key(&sid));
        let mut written = 0;
        if !queued {
            let Some(conn) = self.conns.get_mut(&h) else {
                return;
            };
            let mut send = conn.send_stream(sid);
            match send.write(bytes) {
                Ok(n) => written = n,
                Err(quinn_proto::WriteError::Blocked) => {}
                Err(_) => return,
            }
            if written == bytes.len() {
                if fin {
                    let _ = send.finish();
                }
                return;
            }
        }
        let Some(session) = self.sessions.get_mut(&h) else {
            return;
        };
        let pending = session.pending_out.entry(sid).or_default();
        pending.buf.extend_from_slice(&bytes[written..]);
        pending.fin |= fin;
        if pending.buf.len() > MAX_PENDING_PROTOCOL_BYTES {
            session.pending_out.remove(&sid);
            self.set_last_error("E_LIMIT_EXCEEDED: protocol write backlog");
            self.close_conn_local(
                h,
                H3_EXCESSIVE_LOAD,
                b"protocol write backlog",
                "E_LIMIT_EXCEEDED: protocol write backlog".into(),
            );
            return;
        }
        if queued {
            self.flush_pending(h, sid);
        }
    }

    /// FIN a send stream, after any queued protocol bytes.
    pub(super) fn finish_protocol(&mut self, h: ConnectionHandle, sid: StreamId) {
        if let Some(pending) = self
            .sessions
            .get_mut(&h)
            .and_then(|s| s.pending_out.get_mut(&sid))
        {
            pending.fin = true;
            self.flush_pending(h, sid);
        } else if let Some(conn) = self.conns.get_mut(&h) {
            let _ = conn.send_stream(sid).finish();
        }
    }

    /// Push as much of a stream's queued protocol bytes (and FIN) as the send
    /// window now allows.
    pub(super) fn flush_pending(&mut self, h: ConnectionHandle, sid: StreamId) {
        let Some(mut pending) = self
            .sessions
            .get_mut(&h)
            .and_then(|s| s.pending_out.remove(&sid))
        else {
            return;
        };
        let Some(conn) = self.conns.get_mut(&h) else {
            return;
        };
        let mut send = conn.send_stream(sid);
        if !pending.buf.is_empty() {
            match send.write(&pending.buf) {
                Ok(n) => {
                    pending.buf.drain(..n);
                }
                Err(quinn_proto::WriteError::Blocked) => {}
                // Stream reset/stopped: nothing left to deliver.
                Err(_) => return,
            }
        }
        if pending.buf.is_empty() {
            if pending.fin {
                let _ = send.finish();
            }
            return;
        }
        if let Some(s) = self.sessions.get_mut(&h) {
            s.pending_out.insert(sid, pending);
        }
    }

    pub(super) fn flush_all_pending(&mut self, h: ConnectionHandle) {
        let sids: Vec<StreamId> = self
            .sessions
            .get(&h)
            .map(|s| s.pending_out.keys().copied().collect())
            .unwrap_or_default();
        for sid in sids {
            self.flush_pending(h, sid);
        }
    }

    pub(super) fn parse_control(&mut self, h: ConnectionHandle) {
        let Some(s) = self.sessions.get_mut(&h) else {
            return;
        };
        if self.locally_closed.contains(&h) {
            s.control_rx.clear();
            return;
        }
        let (code, reason): (u32, &[u8]) = loop {
            let buf = &s.control_rx;
            let Some((ftype, n1)) = crate::varint::decode(buf) else {
                return;
            };
            let Some((flen, n2)) = crate::varint::decode(&buf[n1..]) else {
                return;
            };
            if flen > MAX_H3_FRAME_SIZE {
                break (H3_EXCESSIVE_LOAD, b"H3 control frame too large");
            }
            let header = n1 + n2;
            // The frame bound makes this cast safe even on wasm32.
            let total = header + flen as usize;
            if buf.len() < total {
                return;
            }
            if ftype == h3::frame::SETTINGS {
                // RFC 9114 §7.2.4 counts frames, not successful decodes. Only a
                // decoded frame is stored, but a malformed one closes the
                // connection below, and a locally closed connection never parses
                // its control stream again, so no later frame counts as first.
                if s.peer_settings.is_some() {
                    break (H3_FRAME_UNEXPECTED, b"second SETTINGS frame");
                }
                // The complete outer frame leaves no more bytes for a partial
                // setting identifier or value. Reject before applying any pair.
                let Some(ps) = h3::parse_settings(&buf[header..total]) else {
                    break (H3_FRAME_ERROR, b"malformed SETTINGS frame");
                };
                s.qpack_encoder
                    .apply_peer_settings(ps.qpack_max_table_capacity, ps.qpack_blocked_streams);
                if let Some(initial) = true_multi_session_limits(self.wt_max_sessions, &ps) {
                    for flow in s.flow.values_mut() {
                        flow.adopt_initial(initial);
                    }
                }
                s.peer_settings = Some(ps);
            }
            s.control_rx.consume(total);
        };
        s.control_rx.clear();
        self.close_conn_protocol_error(h, code, reason);
    }

    /// Feed peer QPACK encoder-stream instructions into the dynamic table.
    pub(super) fn parse_qpack_encoder(&mut self, h: ConnectionHandle) {
        let mut ici: Option<(StreamId, Vec<u8>)> = None;
        let err = {
            let Some(s) = self.sessions.get_mut(&h) else {
                return;
            };
            if s.qpack_encoder_rx.len() > MAX_H3_FRAME_SIZE as usize {
                Some((
                    QPACK_ENCODER_STREAM_ERROR,
                    b"QPACK encoder stream too large".as_slice(),
                ))
            } else {
                let before = s.qpack_decoder.table().insert_count();
                match h3::feed_encoder_stream(&mut s.qpack_decoder, &s.qpack_encoder_rx) {
                    Ok(n) => {
                        s.qpack_encoder_rx.drain(..n);
                        let after = s.qpack_decoder.table().insert_count();
                        if after > before {
                            let delta = after - before;
                            s.qpack_decoder.note_insert_count_increment(delta);
                            if let Some(decoder_send) = s.qpack_decoder_send {
                                ici =
                                    Some((decoder_send, h3::encode_insert_count_increment(delta)));
                            }
                        }
                        None
                    }
                    Err(_) => Some((
                        QPACK_ENCODER_STREAM_ERROR,
                        b"QPACK encoder stream error".as_slice(),
                    )),
                }
            }
        };
        if let Some((code, reason)) = err {
            self.close_conn_protocol_error(h, code, reason);
            return;
        }
        if let Some((sid, bytes)) = ici {
            self.write_protocol(h, sid, &bytes, false);
        }
    }

    /// Consume peer decoder-stream ACKs / ICI and advance encoder Known Received Count.
    pub(super) fn parse_qpack_decoder(&mut self, h: ConnectionHandle) {
        let err = {
            let Some(s) = self.sessions.get_mut(&h) else {
                return;
            };
            if s.qpack_decoder_rx.len() > MAX_H3_FRAME_SIZE as usize {
                Some((
                    QPACK_DECODER_STREAM_ERROR,
                    b"QPACK decoder stream too large".as_slice(),
                ))
            } else {
                match h3::feed_decoder_stream(&s.qpack_decoder_rx, |ins| {
                    s.qpack_encoder.apply_decoder_instruction(ins)
                }) {
                    Ok(n) => {
                        s.qpack_decoder_rx.drain(..n);
                        None
                    }
                    Err(_) => Some((
                        QPACK_DECODER_STREAM_ERROR,
                        b"QPACK decoder stream error".as_slice(),
                    )),
                }
            }
        };
        if let Some((code, reason)) = err {
            self.close_conn_protocol_error(h, code, reason);
        }
    }
}
