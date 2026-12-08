//! Connection event-loop pump, connect completion, connection loss, and cleanup.

use super::*;

impl WtEndpoint {
    pub(super) fn drive_all(&mut self, now: Instant) {
        let handles: Vec<ConnectionHandle> = self.conns.keys().copied().collect();
        for h in handles {
            self.drive(h, now);
        }
    }

    pub(super) fn drive(&mut self, h: ConnectionHandle, now: Instant) {
        #[cfg(test)]
        {
            *self.drive_counts.entry(h).or_default() += 1;
        }
        loop {
            let ev = match self.conns.get_mut(&h) {
                Some(c) => c.poll(),
                None => return,
            };
            let Some(ev) = ev else { break };
            match ev {
                QuicEvent::Connected => {
                    let Some(&id) = self.handle_to_id.get(&h) else {
                        return;
                    };
                    self.push_event(WtEvent::Connected { conn: id });
                    self.on_connected(h);
                    if self.enable_0rtt {
                        // Match ticket_store unit harness: keep polling after
                        // Connected so NewSessionTicket can land in the store.
                        self.nst_flush_remaining.insert(h, 64);
                    }
                }
                QuicEvent::Stream(StreamEvent::Opened { dir }) => {
                    self.accept_streams(h, dir);
                }
                // quinn's Readable is edge-triggered and not reliably emitted for
                // freshly accepted streams here, so reads are driven by the scan
                // below rather than by this event.
                QuicEvent::Stream(StreamEvent::Readable { .. }) => {}
                QuicEvent::Stream(StreamEvent::Stopped { id, error_code }) => {
                    // Peer STOP_SENDING on OUR send half: writes will fail from
                    // now on. The recv half (if any) is untouched — this is NOT
                    // an inbound reset.
                    self.on_stream_stopped(
                        h,
                        id,
                        classify_peer_stream_code(error_code.into_inner()),
                    );
                }
                QuicEvent::Stream(StreamEvent::Finished { id }) => {
                    // The peer acknowledged our FIN, so it has the close
                    // capsule: release the receive half of that CONNECT stream.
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
                QuicEvent::DatagramReceived => {
                    self.drain_datagrams(h, now);
                }
                QuicEvent::ConnectionLost { reason } => {
                    self.on_connection_lost(h, reason, now);
                    return;
                }
                _ => {}
            }
        }
        self.accept_streams(h, Dir::Uni);
        self.accept_streams(h, Dir::Bi);
        // Drain datagrams BEFORE reading streams: read_streams may end the
        // session (CONNECT-stream FIN -> Closed), and a final datagram must be
        // surfaced ahead of that Closed rather than after it.
        self.drain_datagrams(h, now);
        self.read_streams(h, now);
        self.flush_all_pending(h);
        self.emit_flow_grants(h);
        self.refresh_idle_deadline(h);
    }

    /// Keep the session-less grace deadline in step with the session count:
    /// armed one handshake timeout after the last session ended, disarmed the
    /// moment a session (or a CONNECT awaiting its answer) exists again. Only
    /// connections that already completed a handshake take part; before that
    /// the original CONNECT deadline applies. A session-less connection holds
    /// no `maxSessions` slot while it lingers, as native frees the slot when
    /// the session closes; a later CONNECT on it takes one again.
    pub(super) fn refresh_idle_deadline(&mut self, h: ConnectionHandle) {
        let grace = std::time::Duration::from_millis(self.handshake_timeout_ms);
        let now = self.last_now;
        let Some(s) = self.sessions.get_mut(&h) else {
            return;
        };
        if !s.established {
            return;
        }
        if session_less_after_handshake(s.established, s.active_wt_count()) {
            s.connect_deadline.get_or_insert(now + grace);
            self.session_reservations.remove(&h);
        } else {
            s.connect_deadline = None;
        }
    }

    /// Tear down one connection after quinn reports `ConnectionLost`.
    pub(super) fn on_connection_lost(
        &mut self,
        h: ConnectionHandle,
        reason: quinn_proto::ConnectionError,
        now: Instant,
    ) {
        let Some(&id) = self.handle_to_id.get(&h) else {
            return;
        };
        // Surface any recv data/FIN buffered at loss time BEFORE tearing down —
        // otherwise a final payload that arrives in the same packet as
        // CONNECTION_CLOSE (or on a paused stream) is silently dropped. Unpause
        // only THIS connection's streams so a final drain runs.
        let unpause: Vec<u32> = self
            .stream_index
            .iter()
            .filter(|(_, &(sh, _))| sh == h)
            .map(|(&handle, _)| handle)
            .collect();
        for handle in unpause {
            self.paused.remove(&handle);
        }
        self.read_streams(h, now);
        // Surface the peer's application close code; an idle timeout reports
        // 3990 and other transport-level losses 0. A locally initiated close
        // already emitted its Closed event in `close_conn`, so don't emit a
        // second one.
        if let Some((error, code, detail)) = connection_lost_signal(&reason) {
            if let Some(error) = error {
                self.set_last_error(error);
            }
            self.push_event(WtEvent::ConnectionClosed {
                conn: id,
                code,
                detail,
            });
        }
        // Flush any final frames (e.g. our own CONNECTION_CLOSE) before the
        // connection state is dropped.
        self.flush_conn_transmits(h, now);
        self.cleanup_connection(h, now);
    }

    pub(super) fn cleanup_connection(&mut self, h: ConnectionHandle, now: Instant) {
        self.locally_closed.remove(&h);
        if let Some(conn) = self.conns.remove(&h) {
            // quinn's Endpoint only forgets a connection (CID index, slab slot)
            // once it is told the connection drained.
            if conn.is_closed() && !conn.is_drained() {
                // Closing or draining: let quinn finish that period (see
                // `closing`).
                self.closing.insert(h, conn);
                self.closing_seq.insert(h, self.next_closing_seq);
                self.next_closing_seq += 1;
                self.service_closing(h, now);
                self.bound_closing();
            } else {
                self.retire_quinn_connection(h, conn);
            }
        }
        self.sessions.remove(&h);
        self.handshake_reservations.remove(&h);
        self.session_reservations.remove(&h);
        if let Some(id) = self.handle_to_id.remove(&h) {
            self.id_to_handle.remove(&id);
            self.rate_limiter.release_connection(id, now);
        }
        let paused = &mut self.paused;
        let half_done = &mut self.half_done;
        let rev_index = &mut self.rev_index;
        let stream_reservations = &mut self.stream_reservations;
        let stream_sessions = &mut self.stream_sessions;
        self.stream_index.retain(|handle, &mut (sh, sid)| {
            if sh == h {
                stream_sessions.remove(handle);
                paused.remove(handle);
                half_done.remove(handle);
                rev_index.remove(&(sh, sid));
                stream_reservations.remove(handle);
                false
            } else {
                true
            }
        });
    }

    pub(super) fn note_now(&mut self, now: Instant) {
        if now > self.last_now {
            self.last_now = now;
        }
    }

    /// Retire every connection the engine closed itself. Flushes first so the
    /// CONNECTION_CLOSE frame lands in the caller's output, then drops all
    /// per-connection state. Each public entry point that can run the engine
    /// calls this on its way out.
    pub(super) fn reap_locally_closed(&mut self, now: Instant) {
        if self.locally_closed.is_empty() {
            return;
        }
        let handles: Vec<ConnectionHandle> = self.locally_closed.iter().copied().collect();
        for h in handles {
            self.flush_conn_transmits(h, now);
            self.cleanup_connection(h, now);
        }
    }

    pub(super) fn on_connected(&mut self, h: ConnectionHandle) {
        let Some(conn) = self.conns.get_mut(&h) else {
            return;
        };
        if let Some(ctrl) = conn.streams().open(Dir::Uni) {
            let preamble =
                h3::encode_control_preamble_with(self.wt_max_sessions, &self.qpack_settings);
            #[cfg(test)]
            let preamble = h3::append_settings(preamble, &self.test_extra_settings);
            self.write_protocol(h, ctrl, &preamble, false);
            if let Some(s) = self.sessions.get_mut(&h) {
                s.control_send_stream = Some(ctrl);
            }
        }
        for st in [
            h3::stream_type::QPACK_ENCODER,
            h3::stream_type::QPACK_DECODER,
        ] {
            let Some(conn) = self.conns.get_mut(&h) else {
                return;
            };
            if let Some(id) = conn.streams().open(Dir::Uni) {
                let mut b = Vec::new();
                crate::varint::encode(st, &mut b);
                self.write_protocol(h, id, &b, false);
                if let Some(s) = self.sessions.get_mut(&h) {
                    if st == h3::stream_type::QPACK_DECODER {
                        s.qpack_decoder_send = Some(id);
                    } else if st == h3::stream_type::QPACK_ENCODER {
                        s.qpack_encoder_send = Some(id);
                    }
                }
            }
        }
        if !self.is_server {
            if let Some(bidi) = self
                .conns
                .get_mut(&h)
                .and_then(|c| c.streams().open(Dir::Bi))
            {
                let authority = self
                    .sessions
                    .get(&h)
                    .map(|s| s.authority.clone())
                    .unwrap_or_default();
                let encoded = self
                    .sessions
                    .get_mut(&h)
                    .and_then(|s| {
                        h3::encode_connect_request_with(&mut s.qpack_encoder, &authority, "/").ok()
                    })
                    .unwrap_or_else(|| h3::EncodedHeaders {
                        headers_frame: h3::encode_connect_request(&authority, "/"),
                        encoder_stream: Vec::new(),
                        ric: 0,
                    });
                self.write_encoded_headers(h, bidi, encoded);
                if let Some(s) = self.sessions.get_mut(&h) {
                    s.connect_stream = Some(bidi);
                    s.connect_self_opened = true;
                }
            }
        }
    }
}
