//! Outbound WebTransport stream open, write, finish, reset, and stop.

use super::*;

impl WtEndpoint {
    pub(super) fn emit_stream_reset(&mut self, h: ConnectionHandle, id: StreamId, code: u32) {
        if let Some(stream) = self.stream_handle_for(h, id) {
            let Some(&conn) = self.handle_to_id.get(&h) else {
                return;
            };
            self.push_event(WtEvent::StreamReset { conn, stream, code });
        }
    }

    /// Open a WebTransport stream on `session_id`. `bidi` selects bidirectional
    /// vs unidirectional. Returns the stream handle, or -1 on failure.
    pub fn open_stream(&mut self, conn_id: u32, session_id: u64, bidi: bool) -> i32 {
        self.open_stream_counting(conn_id, session_id, bidi, true)
    }

    /// [`open_stream`](Self::open_stream) retried by an open that waits for a
    /// slot (`waitUntilAvailable`); its refusal was counted on the first try.
    pub fn retry_open_stream(&mut self, conn_id: u32, session_id: u64, bidi: bool) -> i32 {
        self.open_stream_counting(conn_id, session_id, bidi, false)
    }

    fn open_stream_counting(
        &mut self,
        conn_id: u32,
        session_id: u64,
        bidi: bool,
        count_refusal: bool,
    ) -> i32 {
        let Some(&h) = self.id_to_handle.get(&conn_id) else {
            self.set_last_error("E_SESSION_CLOSED: unknown connection");
            return -1;
        };
        let Some(session_sid) = self
            .sessions
            .get(&h)
            .and_then(|s| s.resolve_wt_session(session_id))
        else {
            self.set_last_error("E_SESSION_CLOSED: session not established");
            return -1;
        };
        let blocked_by_peer = self
            .sessions
            .get(&h)
            .and_then(|s| s.flow.get(&session_sid))
            .is_some_and(|flow| !flow.may_open(bidi));
        if blocked_by_peer {
            self.set_last_error("E_LIMIT_EXCEEDED: WebTransport stream limit reached");
            return -1;
        }
        let stream_kind = if bidi {
            StreamKind::Bidi
        } else {
            StreamKind::Uni
        };
        let dir = if bidi { Dir::Bi } else { Dir::Uni };
        let handle = self.next_stream;
        let Some(next_stream) = self.next_stream.checked_add(1) else {
            self.set_last_error("E_LIMIT_EXCEEDED: stream handle space exhausted");
            return -1;
        };
        // Reserve the application-visible capacity before opening the QUIC
        // stream. A rejected limit+1 open must not leave an untracked QUIC
        // stream (and its already-written WT header) alive behind the facade.
        let reserved = if count_refusal {
            self.governor
                .reserve_stream(conn_id, session_id, stream_kind)
        } else {
            self.governor
                .retry_reserve_stream(conn_id, session_id, stream_kind)
        };
        let reservation = match reserved {
            Ok(reservation) => reservation,
            Err(err) => {
                self.set_last_error(err);
                return -1;
            }
        };
        let Some(conn) = self.conns.get_mut(&h) else {
            self.set_last_error("E_SESSION_CLOSED: connection missing");
            return -1;
        };
        let Some(sid) = conn.streams().open(dir) else {
            self.set_last_error("E_LIMIT_EXCEEDED: stream capacity unavailable");
            return -1;
        };
        if let Some(flow) = self
            .sessions
            .get_mut(&h)
            .and_then(|s| s.flow.get_mut(&session_sid))
        {
            flow.note_opened(bidi);
        }
        // WT stream header: signal type + session id.
        let mut header = Vec::new();
        let signal = if bidi {
            h3::frame::WT_BIDI
        } else {
            h3::stream_type::WT_UNI
        };
        crate::varint::encode(signal, &mut header);
        crate::varint::encode(session_id, &mut header);
        // Queued, not dropped, when the send window is closed: the header goes
        // out ahead of any payload once credit opens.
        self.write_protocol(h, sid, &header, false);

        self.next_stream = next_stream;
        self.index_insert(handle, h, sid, session_id);
        // Self-opened uni has no recv half on our side.
        self.half_done
            .insert(handle, if bidi { 0 } else { HALF_RECV });
        if bidi {
            if let Some(s) = self.sessions.get_mut(&h) {
                s.self_bidi.insert(sid, handle);
            }
        }
        self.stream_reservations.insert(handle, reservation);
        handle as i32
    }

    pub fn stream_write(&mut self, stream: u32, data: &[u8]) -> i64 {
        let Some(&(h, sid)) = self.stream_index.get(&stream) else {
            self.set_last_error("E_STREAM_RESET: unknown stream");
            return -1;
        };
        if !self.has_send_half(sid) {
            self.set_last_error("E_INVALID_ARGUMENT: stream has no send half");
            return -1;
        }
        if self
            .half_done
            .get(&stream)
            .is_some_and(|bits| bits & SEND_SESSION_GONE != 0)
        {
            self.set_last_error("E_SESSION_CLOSED: the stream's session has ended");
            return -1;
        }
        // Queued protocol bytes (stream-type header) must reach the wire
        // before any payload byte; until they do the stream is blocked.
        self.flush_pending(h, sid);
        if self
            .sessions
            .get(&h)
            .is_some_and(|s| s.pending_out.contains_key(&sid))
        {
            self.set_last_error("E_BACKPRESSURE_TIMEOUT: stream write blocked");
            return 0;
        }
        // The peer's data limit covers body bytes only; the stream header was
        // written by `open_stream` and is never counted or held back.
        let flow_key = self.stream_sessions.get(&stream).and_then(|&session_id| {
            self.sessions
                .get(&h)?
                .resolve_wt_session(session_id)
                .filter(|sid| self.sessions[&h].flow.contains_key(sid))
        });
        let allowed = match flow_key {
            Some(key) => self.sessions[&h].flow[&key].writable(data.len()),
            None => data.len(),
        };
        if allowed == 0 && !data.is_empty() {
            self.set_last_error("E_BACKPRESSURE_TIMEOUT: stream write blocked");
            return 0;
        }
        match self.conns.get_mut(&h) {
            Some(c) => match c.send_stream(sid).write(&data[..allowed]) {
                Ok(n) => {
                    if let Some(flow) = flow_key.and_then(|key| {
                        self.sessions.get_mut(&h).and_then(|s| s.flow.get_mut(&key))
                    }) {
                        flow.note_written(n);
                    }
                    n as i64
                }
                Err(quinn_proto::WriteError::Blocked) => {
                    self.set_last_error("E_BACKPRESSURE_TIMEOUT: stream write blocked");
                    0
                }
                Err(_) => {
                    self.set_last_error("E_STREAM_RESET: stream write failed");
                    -1
                }
            },
            None => {
                self.set_last_error("E_SESSION_CLOSED: connection missing");
                -1
            }
        }
    }

    fn has_send_half(&self, sid: StreamId) -> bool {
        stream_halves(self.is_server, sid).0
    }

    fn has_recv_half(&self, sid: StreamId) -> bool {
        stream_halves(self.is_server, sid).1
    }

    /// FIN the send half. A no-op for a stream with no send half (a peer-opened
    /// uni), like every op here on a half the stream does not have.
    ///
    /// The half is not done yet: it keeps its index entry and its stream slot
    /// until the peer acknowledges the FIN (`StreamFinished`), stops it or it
    /// is reset, as a native send half holds its slot until its FIN is acked.
    pub fn stream_finish(&mut self, stream: u32) {
        if let Some(&(h, sid)) = self.stream_index.get(&stream) {
            if self.has_send_half(sid) {
                self.finish_protocol(h, sid);
            } else {
                self.mark_stream_half_done(stream, HALF_SEND);
            }
        }
    }

    pub fn stream_reset(&mut self, stream: u32, code: u32) {
        if let Some(&(h, sid)) = self.stream_index.get(&stream) {
            let has_send = self.has_send_half(sid);
            if let Some(c) = self.conns.get_mut(&h).filter(|_| has_send) {
                let _ = c.send_stream(sid).reset(remap_wt_app_error(code));
            }
            if let Some(s) = self.sessions.get_mut(&h) {
                s.pending_out.remove(&sid);
            }
            self.mark_stream_half_done(stream, HALF_SEND);
        }
    }

    /// STOP_SENDING on the recv half: tell the peer to stop sending on this
    /// stream (the WebTransport equivalent of cancelling a ReadableStream).
    pub fn stream_stop(&mut self, stream: u32, code: u32) {
        if let Some(&(h, sid)) = self.stream_index.get(&stream) {
            let has_recv = self.has_recv_half(sid);
            if let Some(c) = self.conns.get_mut(&h).filter(|_| has_recv) {
                let _ = c.recv_stream(sid).stop(remap_wt_app_error(code));
            }
            // The receive half is over: drop its read-side entry so the stream
            // is not read again (which would complete it a second time).
            if let Some(s) = self.sessions.get_mut(&h) {
                if s.in_streams
                    .get(&sid)
                    .is_some_and(|st| st.handle == Some(stream))
                {
                    s.in_streams.remove(&sid);
                }
                if s.self_bidi.get(&sid) == Some(&stream) {
                    s.self_bidi.remove(&sid);
                }
            }
            self.paused.remove(&stream);
            self.mark_stream_half_done(stream, HALF_RECV);
        }
    }
}
