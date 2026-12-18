//! Inbound stream acceptance, read scheduling, self-bidi outcome, and raw stream reader.

use super::*;

impl WtEndpoint {
    pub(super) fn accept_streams(&mut self, h: ConnectionHandle, dir: Dir) {
        loop {
            let id = match self.conns.get_mut(&h) {
                Some(c) => c.streams().accept(dir),
                None => return,
            };
            let Some(id) = id else { break };
            if let Some(s) = self.sessions.get_mut(&h) {
                s.in_streams.entry(id).or_insert(InStream {
                    kind: None,
                    is_bidi: dir == Dir::Bi,
                    sid_read: false,
                    wt_session_id: None,
                    handle: None,
                    connect_admitted: false,
                    request_headers_seen: false,
                    buf: FrameBuf::default(),
                });
            }
        }
    }

    /// A peer stream whose handle the host paused (or has not accepted yet).
    pub(super) fn in_stream_paused(&self, h: ConnectionHandle, id: StreamId) -> bool {
        self.sessions
            .get(&h)
            .and_then(|s| s.in_streams.get(&id))
            .and_then(|st| st.handle)
            .is_some_and(|handle| self.paused.contains(&handle))
    }

    /// Read every non-paused readable stream on a connection. CONNECT streams
    /// are processed LAST: a FIN on the primary ends the connection session
    /// (emitting Closed), and any WT stream data co-arriving in the same flight
    /// must be surfaced first so a final payload is not dropped behind Closed.
    // Visits every non-paused stream per drive: see the exception (proposal-p4
    // 4.61) on `poll_transmits` in events.rs.
    pub(super) fn read_streams(&mut self, h: ConnectionHandle, now: Instant) {
        let connect_ids: HashSet<StreamId> = self
            .sessions
            .get(&h)
            .map(|s| s.all_connect_streams().collect())
            .unwrap_or_default();
        let ids: Vec<StreamId> = {
            let Some(s) = self.sessions.get(&h) else {
                return;
            };
            let mut ids: Vec<StreamId> = s
                .in_streams
                .iter()
                .filter(|(id, st)| {
                    !connect_ids.contains(id)
                        && st.handle.is_none_or(|hd| !self.paused.contains(&hd))
                })
                .map(|(id, _)| *id)
                .collect();
            ids.extend(
                s.self_bidi
                    .iter()
                    .filter(|(id, hd)| !connect_ids.contains(id) && !self.paused.contains(hd))
                    .map(|(id, _)| *id),
            );
            ids.extend(s.pending_client_connects.keys().copied());
            ids
        };
        for id in ids {
            self.read_one(h, id, now);
        }
        // CONNECT streams last (server: in in_streams; client: self-opened).
        for cid in connect_ids {
            self.read_one(h, cid, now);
        }
    }

    pub(super) fn on_self_bidi_read_outcome(
        &mut self,
        h: ConnectionHandle,
        id: StreamId,
        handle: u32,
        conn: u32,
        outcome: ReadOutcome,
    ) {
        match outcome {
            ReadOutcome::Finished => {
                if let Some(s) = self.sessions.get_mut(&h) {
                    s.self_bidi.remove(&id);
                }
                self.paused.remove(&handle);
                self.mark_stream_half_done(handle, HALF_RECV);
            }
            ReadOutcome::Reset(code) => {
                if let Some(code) = classify_peer_stream_code(code) {
                    self.push_event(WtEvent::StreamReset {
                        conn,
                        stream: handle,
                        code,
                    });
                }
                if let Some(s) = self.sessions.get_mut(&h) {
                    s.self_bidi.remove(&id);
                }
                self.paused.remove(&handle);
                self.mark_stream_half_done(handle, HALF_RECV);
            }
            ReadOutcome::Open => {}
        }
    }

    /// A CONNECT stream ended (FIN or reset). On an established session that is
    /// a peer-initiated close that carried no `WT_CLOSE_SESSION` capsule, so the
    /// session ends with code 0 and the QUIC connection survives. A primary
    /// CONNECT that ends *before* it was answered is a handshake failure and
    /// still fails the whole connection, so `ready` rejects.
    pub(super) fn on_connect_stream_ended(
        &mut self,
        h: ConnectionHandle,
        id: StreamId,
        is_primary_connect: bool,
    ) {
        let established = self
            .sessions
            .get(&h)
            .map(|s| s.primary.established())
            .unwrap_or(false);
        if is_primary_connect && !established {
            self.fail_session_before_establish(
                h,
                "E_SESSION_CLOSED: CONNECT ended before a response".into(),
            );
            return;
        }
        self.end_wt_session(h, id, 0, String::new(), String::new());
    }
}

/// Read up to `max_bytes` into `out`. Room for `max_bytes.min(buf_cap)` is
/// reserved when the first payload chunk arrives, so a stream with nothing
/// readable costs no allocation.
pub(super) fn read_stream(
    conn: Option<&mut Connection>,
    id: StreamId,
    out: &mut Vec<u8>,
    max_bytes: usize,
    buf_cap: usize,
) -> ReadOutcome {
    let Some(conn) = conn else {
        return ReadOutcome::Open;
    };
    let mut rs = conn.recv_stream(id);
    let mut chunks = match rs.read(true) {
        Ok(c) => c,
        // Already fully consumed and retired by quinn.
        Err(quinn_proto::ReadableError::ClosedStream) => return ReadOutcome::Finished,
        Err(_) => return ReadOutcome::Open,
    };
    let mut outcome = ReadOutcome::Open;
    // Queue capacity governs payload bytes, not terminal stream state. Probe
    // with a zero-length read when the byte budget is full: quinn reports FIN
    // or RESET without consuming buffered payload, while a pending data chunk
    // yields an empty chunk and remains under transport flow control.
    if max_bytes == 0 {
        outcome = match chunks.next(0) {
            Ok(None) => ReadOutcome::Finished,
            Err(quinn_proto::ReadError::Reset(code)) => ReadOutcome::Reset(code.into_inner()),
            Ok(Some(_)) | Err(_) => ReadOutcome::Open,
        };
        let _ = chunks.finalize();
        return outcome;
    }
    while out.len() < max_bytes {
        let remaining = max_bytes - out.len();
        match chunks.next(remaining) {
            Ok(Some(chunk)) => {
                if !chunk_carries_payload(chunk.bytes.len()) {
                    break;
                }
                if out.capacity() == 0 {
                    out.reserve(max_bytes.min(buf_cap));
                }
                out.extend_from_slice(&chunk.bytes);
            }
            Ok(None) => {
                outcome = ReadOutcome::Finished;
                break;
            }
            Err(quinn_proto::ReadError::Reset(code)) => {
                outcome = ReadOutcome::Reset(code.into_inner());
                break;
            }
            Err(_) => break,
        }
    }
    let _ = chunks.finalize();
    outcome
}

impl WtEndpoint {
    pub(super) fn read_self_bidi(&mut self, h: ConnectionHandle, id: StreamId, handle: u32) {
        let Some(&conn) = self.handle_to_id.get(&h) else {
            return;
        };
        let mut final_outcome = ReadOutcome::Open;
        for _ in 0..MAX_READ_BATCHES_PER_PUMP {
            if !self.has_event_slot_capacity(1) {
                self.set_last_error("E_QUEUE_FULL: event queue item cap reached");
                self.enqueue_capacity_waiter(h);
                return;
            }
            let read_limit = self.stream_bytes_available(conn, handle);
            let mut data = Vec::new();
            let outcome = read_stream(
                self.conns.get_mut(&h),
                id,
                &mut data,
                read_limit,
                DATA_READ_BUF_CAP,
            );
            let made_progress = !data.is_empty();
            if should_backpressure_zero_progress_read(
                read_limit,
                made_progress,
                outcome == ReadOutcome::Open,
            ) {
                self.enqueue_capacity_waiter(h);
                return;
            }
            let finished = outcome == ReadOutcome::Finished;
            if should_emit_self_bidi_chunk(made_progress, finished) {
                self.push_event(WtEvent::StreamData {
                    conn,
                    stream: handle,
                    fin: finished,
                    data,
                });
            }
            final_outcome = outcome;
            if should_stop_read_batch(outcome == ReadOutcome::Open, made_progress) {
                break;
            }
        }
        self.on_self_bidi_read_outcome(h, id, handle, conn, final_outcome);
    }
}
