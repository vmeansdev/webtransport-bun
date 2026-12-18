//! Stream flow-control grants, retirement, handle indexing, pause/resume, and STOP_SENDING.

use super::*;

impl WtEndpoint {
    pub(super) fn in_stream_read_limit(&self, h: ConnectionHandle, id: StreamId) -> usize {
        let Some(session) = self.sessions.get(&h) else {
            return 0;
        };
        let Some(stream) = session.in_streams.get(&id) else {
            return 0;
        };
        let Some(kind) = stream.kind else {
            return 1;
        };
        if matches!(kind, h3::stream_type::WT_UNI | h3::frame::WT_BIDI) {
            if stream.wt_session_id.is_none() {
                return 1;
            }
            let Some(handle) = stream.handle else {
                return 0;
            };
            let Some(&conn) = self.handle_to_id.get(&h) else {
                return 0;
            };
            return self.stream_bytes_available(conn, handle);
        }
        PROTOCOL_READ_CHUNK
    }

    /// What stream `handle` may queue for the host right now: the least of
    /// its own, its session's and the global budget. A stream always has a
    /// session by the time it has a handle; one without reads nothing.
    pub(super) fn stream_bytes_available(&self, conn: u32, handle: u32) -> usize {
        self.stream_sessions.get(&handle).map_or(0, |&session_id| {
            self.governor
                .available_event_bytes(conn, session_id, Some(handle))
        })
    }

    /// A peer stream that ended before its session id was read cannot be
    /// attributed to a session, yet the peer counted it against one. Count it as
    /// opened and released on every live session of the connection so the two
    /// views do not drift (a deliberate over-grant; the governor still caps
    /// concurrency). Only streams that are WebTransport streams, or whose type
    /// is still unknown, qualify; control, QPACK and CONNECT streams do not.
    pub(super) fn release_unattributed_stream(&mut self, h: ConnectionHandle, id: StreamId) {
        let Some(s) = self.sessions.get_mut(&h) else {
            return;
        };
        let Some(st) = s.in_streams.get(&id) else {
            return;
        };
        if st.wt_session_id.is_some() || st.handle.is_some() {
            return;
        }
        let may_be_wt = st.kind.is_none_or(|kind| {
            matches!(
                classify_peer_stream_kind(kind, st.is_bidi),
                PeerStreamClass::WebTransport
            )
        });
        if !may_be_wt {
            return;
        }
        let kind = st.stream_kind();
        for rec in s.recv_flow.values_mut() {
            rec.flow.note_peer_opened(kind);
            rec.flow.note_released(kind);
        }
    }

    /// Write the newest `WT_MAX_STREAMS` limit for every live session that is
    /// due one. A session whose CONNECT stream has queued bytes keeps its grant
    /// due (it carries the newest value later); nothing is written for a
    /// session that no longer resolves.
    pub(super) fn emit_flow_grants(&mut self, h: ConnectionHandle) {
        use crate::capsule::{flow_capsule_data_frame, FlowCapsule};
        let mut grants: Vec<(StreamId, FlowCapsule, u64)> = Vec::new();
        if let Some(s) = self.sessions.get_mut(&h) {
            let live: Vec<StreamId> = s
                .recv_flow
                .keys()
                .copied()
                .filter(|sid| {
                    s.resolve_wt_session(u64::from(*sid)).is_some()
                        && !s.pending_out.contains_key(sid)
                })
                .collect();
            for sid in live {
                let Some(rec) = s.recv_flow.get_mut(&sid) else {
                    continue;
                };
                if let Some(limit) = rec.flow.take_due_grant(StreamKind::Bidi) {
                    grants.push((sid, FlowCapsule::MaxStreamsBidi, limit));
                }
                if let Some(limit) = rec.flow.take_due_grant(StreamKind::Uni) {
                    grants.push((sid, FlowCapsule::MaxStreamsUni, limit));
                }
            }
        }
        for (sid, kind, limit) in grants {
            self.write_protocol(h, sid, &flow_capsule_data_frame(kind, limit), false);
        }
    }

    /// Drop the read-side state of a finished/reset peer-accepted stream so it
    /// is no longer polled. Recv-only (uni) WT streams also release their
    /// write-side index entry — there is nothing left to address.
    pub(super) fn retire_in_stream(&mut self, h: ConnectionHandle, id: StreamId) {
        let Some(s) = self.sessions.get_mut(&h) else {
            return;
        };
        if let Some(st) = s.in_streams.remove(&id) {
            if let Some(hd) = st.handle {
                self.paused.remove(&hd);
                self.mark_stream_half_done(hd, HALF_RECV);
            }
        }
    }

    /// Record that one half of a WT stream is done; when both halves are done
    /// the handle's index/pause/tracking state is released. Uni streams have
    /// their missing half pre-marked at registration, so they release on their
    /// single half's completion.
    /// A handle that is no longer indexed was already released: nothing to do.
    pub(super) fn mark_stream_half_done(&mut self, handle: u32, bit: u8) {
        if !self.stream_index.contains_key(&handle) {
            return;
        }
        let bits = self.half_done.entry(handle).or_insert(0);
        *bits |= bit;
        if *bits & (HALF_RECV | HALF_SEND) == HALF_RECV | HALF_SEND {
            let counted = *bits & STREAM_COUNTED != 0;
            self.half_done.remove(&handle);
            if counted {
                self.release_counted_stream(handle);
            }
            self.index_remove(handle);
            self.paused.remove(&handle);
            self.stream_reservations.remove(&handle);
        }
    }

    /// Give the credit of a finished, counted peer stream back to its session.
    /// Must run before `index_remove` erases where the stream lived.
    pub(super) fn release_counted_stream(&mut self, handle: u32) {
        let Some(&(h, id)) = self.stream_index.get(&handle) else {
            return;
        };
        let Some(&session_id) = self.stream_sessions.get(&handle) else {
            return;
        };
        let kind = StreamKind::from_bidi(id.dir() == Dir::Bi);
        if let Some(s) = self.sessions.get_mut(&h) {
            release_recv_credit(&mut s.recv_flow, session_id, kind);
        }
    }

    /// Insert a WT stream handle <-> (connection, quinn stream id) mapping into
    /// both the forward and reverse indexes, and record its session id.
    pub(super) fn index_insert(
        &mut self,
        handle: u32,
        h: ConnectionHandle,
        sid: StreamId,
        session_id: u64,
    ) {
        self.stream_index.insert(handle, (h, sid));
        self.rev_index.insert((h, sid), handle);
        self.stream_sessions.insert(handle, session_id);
    }

    /// Remove a WT stream handle from both indexes.
    pub(super) fn index_remove(&mut self, handle: u32) {
        if let Some((h, sid)) = self.stream_index.remove(&handle) {
            self.rev_index.remove(&(h, sid));
        }
        self.stream_sessions.remove(&handle);
    }

    /// Resolve a quinn StreamId to the WT stream handle it is surfaced as (O(1)).
    pub(super) fn stream_handle_for(&self, h: ConnectionHandle, id: StreamId) -> Option<u32> {
        self.sessions
            .get(&h)
            .and_then(|s| {
                s.in_streams
                    .get(&id)
                    .and_then(|st| st.handle)
                    .or_else(|| s.self_bidi.get(&id).copied())
            })
            // Self-opened uni streams have no recv-side entry, only the index.
            .or_else(|| self.rev_index.get(&(h, id)).copied())
    }

    /// Peer STOP_SENDING on our send half: surface the code (none for
    /// `WT_SESSION_GONE`, see `classify_peer_stream_code`), answer with
    /// RESET_STREAM echoing it, and retire the send half (one stopped with
    /// `WT_SESSION_GONE` waits for the session's end instead). The recv half keeps
    /// flowing. quinn leaves a stopped send half open until the application
    /// resets it, which would keep the stream and the peer's stream credit
    /// alive until the connection closes; native's quinn `SendStream` resets
    /// with the peer's code too.
    pub(super) fn on_stream_stopped(
        &mut self,
        h: ConnectionHandle,
        id: StreamId,
        error_code: VarInt,
    ) {
        let code = classify_peer_stream_code(error_code.into_inner());
        if let Some(stream) = self.stream_handle_for(h, id) {
            let Some(&conn) = self.handle_to_id.get(&h) else {
                return;
            };
            self.reset_stopped(h, id, error_code);
            match code {
                Some(code) => {
                    self.push_event(WtEvent::StreamStopped { conn, stream, code });
                    self.mark_stream_half_done(stream, HALF_SEND);
                }
                // The peer's session ended under the stream, ahead of its
                // close reaching us: keep the half until our session ends
                // with it, so a write meanwhile reports the session's end.
                None if self.stream_index.contains_key(&stream) => {
                    *self.half_done.entry(stream).or_insert(0) |= SEND_SESSION_GONE;
                }
                None => {}
            }
            return;
        }
        // No WT stream handle: a bidi request/CONNECT stream whose peer no
        // longer wants our send half (it stopped it when it ended the session).
        if id.dir() == Dir::Bi {
            let code = code.unwrap_or(crate::wt_error::WT_SESSION_GONE);
            self.reset_stopped(h, id, VarInt::from_u32(code));
            self.stop_recv_after_close(h, id);
        }
    }

    /// The peer acknowledged every byte and the FIN of our send half. A WT
    /// stream reports it and retires the half; quinn reports it at most once,
    /// and never for a half that was reset (a stopped half is reset at once).
    pub(super) fn on_stream_finished(&mut self, h: ConnectionHandle, id: StreamId) {
        if let Some(stream) = self.stream_handle_for(h, id) {
            let send_open = self.stream_index.contains_key(&stream)
                && self.half_done.get(&stream).copied().unwrap_or(0) & HALF_SEND == 0;
            if !send_open {
                return;
            }
            if let Some(&conn) = self.handle_to_id.get(&h) {
                self.push_event(WtEvent::StreamFinished { conn, stream });
            }
            self.mark_stream_half_done(stream, HALF_SEND);
            return;
        }
        self.stop_recv_after_close(h, id);
    }

    fn stop_recv_after_close(&mut self, h: ConnectionHandle, id: StreamId) {
        let closing = self
            .sessions
            .get_mut(&h)
            .is_some_and(|s| s.connect_stop_after_fin_ack.remove(&id));
        if closing {
            if let Some(conn) = self.conns.get_mut(&h) {
                let _ = conn.recv_stream(id).stop(VarInt::from_u32(0));
            }
        }
    }

    fn reset_stopped(&mut self, h: ConnectionHandle, id: StreamId, code: VarInt) {
        if let Some(conn) = self.conns.get_mut(&h) {
            let _ = conn.send_stream(id).reset(code);
        }
        if let Some(s) = self.sessions.get_mut(&h) {
            s.pending_out.remove(&id);
        }
    }

    /// Pause reading a WT stream: inbound data stays in quinn's recv buffer,
    /// letting QUIC flow control throttle the sender.
    pub fn stream_pause(&mut self, stream: u32) {
        if self.stream_index.contains_key(&stream) {
            self.paused.insert(stream);
        }
    }

    /// Resume a paused WT stream and immediately drain what buffered.
    pub fn stream_resume(&mut self, stream: u32) {
        if self.paused.remove(&stream) {
            if let Some(&(h, _)) = self.stream_index.get(&stream) {
                let now = Instant::now();
                self.note_now(now);
                self.read_streams(h, now);
                self.reap_locally_closed(now);
            }
        }
    }
}
