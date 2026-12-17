//! Single-stream bounded batch read and backpressure pump.

use super::*;

#[cfg(test)]
thread_local! {
    pub(super) static PROTOCOL_READS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[derive(Clone, Copy)]
enum ProtocolStream {
    Primary,
    Pending,
    Extra,
}

impl WtEndpoint {
    pub(super) fn read_one(&mut self, h: ConnectionHandle, id: StreamId, now: Instant) {
        // Client's self-opened primary CONNECT stream.
        let is_connect_self = self
            .sessions
            .get(&h)
            .map(|s| s.connect_self_opened && s.connect_stream == Some(id))
            .unwrap_or(false);
        if is_connect_self {
            self.read_primary_connect(h, id);
            return;
        }

        // Client secondary CONNECT awaiting 200.
        let is_pending = self
            .sessions
            .get(&h)
            .is_some_and(|s| s.pending_client_connects.contains_key(&id));
        if is_pending {
            self.read_pending_connect(h, id);
            return;
        }

        // Client secondary CONNECT already latched into extra_sessions.
        let is_extra_self = self
            .sessions
            .get(&h)
            .is_some_and(|s| s.connect_self_opened && s.extra_sessions.contains(&id));
        if is_extra_self {
            self.read_extra_connect(h, id);
            return;
        }

        // Peer-accepted streams (control / qpack / CONNECT / WT).
        let in_stream = self
            .sessions
            .get(&h)
            .map(|s| s.in_streams.contains_key(&id))
            .unwrap_or(false);
        if in_stream {
            self.read_peer_in_stream(h, id, now);
            return;
        }

        // Self-opened bidi WT stream (peer's reply half).
        let handle = self
            .sessions
            .get(&h)
            .and_then(|s| s.self_bidi.get(&id).copied());
        if let Some(handle) = handle {
            self.read_self_bidi(h, id, handle);
        }
    }

    fn read_protocol_chunks(
        &mut self,
        h: ConnectionHandle,
        id: StreamId,
        mut kind: ProtocolStream,
    ) -> ReadOutcome {
        let mut final_outcome = ReadOutcome::Open;
        for _ in 0..MAX_READ_BATCHES_PER_PUMP {
            // While a complete section waits for encoder inserts, let QUIC
            // hold further bytes, but keep observing a peer reset.
            let limit = if self.qpack_read_blocked(h, id) {
                0
            } else {
                PROTOCOL_READ_CHUNK
            };
            let mut data = Vec::with_capacity(limit.min(PROTOCOL_READ_BUF_CAP));
            #[cfg(test)]
            PROTOCOL_READS.with(|count| count.set(count.get() + 1));
            let outcome = read_stream(self.conns.get_mut(&h), id, &mut data, limit);
            let made_progress = !data.is_empty();
            if made_progress {
                match kind {
                    ProtocolStream::Primary => {
                        if let Some(s) = self.sessions.get_mut(&h) {
                            s.connect_rx.extend_from_slice(&data);
                        }
                        self.parse_client_connect(h);
                    }
                    ProtocolStream::Pending => {
                        if let Some(pending) = self
                            .sessions
                            .get_mut(&h)
                            .and_then(|s| s.pending_client_connects.get_mut(&id))
                        {
                            pending.rx.extend_from_slice(&data);
                        }
                        self.parse_pending_client_connect(h, id);
                        // A 2xx may promote this stream in the middle of
                        // a bounded read batch. Later chunks are capsules.
                        if self
                            .sessions
                            .get(&h)
                            .is_some_and(|s| s.extra_sessions.contains(&id))
                        {
                            kind = ProtocolStream::Extra;
                        }
                    }
                    ProtocolStream::Extra => {
                        if let Some(s) = self.sessions.get_mut(&h) {
                            s.extra_rx.entry(id).or_default().extend_from_slice(&data);
                        }
                        self.parse_extra_connect_capsules(h, id);
                    }
                }
            }
            if self.locally_closed.contains(&h) {
                // A protocol error takes precedence over FIN in this read.
                return ReadOutcome::Open;
            }
            final_outcome = outcome;
            if should_stop_read_batch(outcome == ReadOutcome::Open, made_progress) {
                break;
            }
        }
        if final_outcome == ReadOutcome::Finished && self.qpack_read_blocked(h, id) {
            ReadOutcome::Open
        } else {
            final_outcome
        }
    }

    fn read_primary_connect(&mut self, h: ConnectionHandle, id: StreamId) {
        let final_outcome = self.read_protocol_chunks(h, id, ProtocolStream::Primary);
        // The peer FINning/resetting the CONNECT stream ends the WT session
        // (graceful close) even though the QUIC connection stays alive.
        if matches!(final_outcome, ReadOutcome::Finished | ReadOutcome::Reset(_)) {
            self.on_connect_stream_ended(h, id, true);
        }
    }

    fn read_pending_connect(&mut self, h: ConnectionHandle, id: StreamId) {
        let final_outcome = self.read_protocol_chunks(h, id, ProtocolStream::Pending);
        if matches!(final_outcome, ReadOutcome::Finished | ReadOutcome::Reset(_)) {
            // Only emit SessionClosed if this CONNECT was still pending
            // (Failure path already closed + reset/stop'd).
            if self
                .sessions
                .get(&h)
                .is_some_and(|s| s.pending_client_connects.contains_key(&id))
            {
                self.reset_pending_connect(h, id, 0);
                if let Some(&conn) = self.handle_to_id.get(&h) {
                    self.push_session_closed(
                        conn,
                        u64::from(id),
                        0,
                        String::new(),
                        "E_SESSION_CLOSED: CONNECT ended before a response".into(),
                    );
                }
            }
            // The 200 and the peer's FIN arrived together: the CONNECT is
            // an established session by now, and its end is processed
            // like any other (a close capsule already handled it).
            let promoted = self
                .sessions
                .get(&h)
                .is_some_and(|s| s.extra_sessions.contains(&id));
            if promoted {
                self.on_connect_stream_ended(h, id, false);
            }
        }
    }

    fn read_extra_connect(&mut self, h: ConnectionHandle, id: StreamId) {
        let final_outcome = self.read_protocol_chunks(h, id, ProtocolStream::Extra);
        if matches!(final_outcome, ReadOutcome::Finished | ReadOutcome::Reset(_)) {
            self.on_connect_stream_ended(h, id, false);
        }
    }

    fn read_peer_in_stream(&mut self, h: ConnectionHandle, id: StreamId, now: Instant) {
        let required_slots = self.required_event_slots_for_read(h, id);
        let mut final_outcome = ReadOutcome::Open;
        for _ in 0..MAX_READ_BATCHES_PER_PUMP {
            if self.in_stream_paused(h, id) {
                break;
            }
            if should_wait_for_event_slots(
                required_slots,
                self.has_event_slot_capacity(required_slots),
            ) {
                self.set_last_error("E_QUEUE_FULL: event queue item cap reached");
                self.enqueue_capacity_waiter(h);
                return;
            }
            if self.qpack_read_blocked(h, id) {
                final_outcome = read_stream(self.conns.get_mut(&h), id, &mut Vec::new(), 0);
                break;
            }
            let read_limit = self.in_stream_read_limit(h, id);
            let mut data = Vec::with_capacity(read_limit.min(DATA_READ_BUF_CAP));
            let outcome = read_stream(self.conns.get_mut(&h), id, &mut data, read_limit);
            let made_progress = !data.is_empty();
            if should_backpressure_zero_progress_read(
                read_limit,
                made_progress,
                outcome == ReadOutcome::Open,
            ) {
                self.enqueue_capacity_waiter(h);
                return;
            }
            self.process_in_stream(h, id, &data, outcome == ReadOutcome::Finished, now);
            final_outcome = outcome;
            if should_stop_read_batch(outcome == ReadOutcome::Open, made_progress) {
                break;
            }
        }
        let Some(s) = self.sessions.get(&h) else {
            return;
        };
        let is_connect_stream = s.is_wt_connect(id);
        let is_primary_connect = s.connect_stream == Some(id);
        match final_outcome {
            // The complete field section can still be decoded when the
            // encoder stream catches up, even if its own stream has a FIN.
            ReadOutcome::Finished if self.qpack_read_blocked(h, id) => return,
            ReadOutcome::Finished => {
                self.release_unattributed_stream(h, id);
                self.retire_in_stream(h, id);
            }
            ReadOutcome::Reset(code) => {
                // end_wt_session cancels the read for an established CONNECT.
                if !is_connect_stream
                    && s.in_streams.get(&id).is_some_and(|st| {
                        st.is_bidi && st.kind.is_none_or(|k| k == h3::frame::HEADERS)
                    })
                {
                    self.cancel_qpack_read(h, id);
                }
                if let Some(code) = classify_peer_stream_code(code) {
                    self.emit_stream_reset(h, id, code);
                }
                self.release_unattributed_stream(h, id);
                self.retire_in_stream(h, id);
            }
            ReadOutcome::Open => {}
        }
        // Primary CONNECT end tears down the QUIC connection session.
        // Extra-session CONNECT end only retires that WT session.
        if is_connect_stream
            && matches!(final_outcome, ReadOutcome::Finished | ReadOutcome::Reset(_))
        {
            self.on_connect_stream_ended(h, id, is_primary_connect);
        }
    }

    fn read_self_bidi(&mut self, h: ConnectionHandle, id: StreamId, handle: u32) {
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
            let mut data = Vec::with_capacity(read_limit.min(DATA_READ_BUF_CAP));
            let outcome = read_stream(self.conns.get_mut(&h), id, &mut data, read_limit);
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
