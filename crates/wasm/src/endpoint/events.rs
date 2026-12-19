//! Outbound transmit polling, timers/timeouts, and JS event queue encoding.

use super::*;

impl WtEndpoint {
    /// Queue `ev` for the host. Every event but a close counts against
    /// [`MAX_PENDING_EVENTS`]. A `SessionClosed` or `ConnectionClosed` is
    /// always admitted: dropping one would leave JS waiting on a `closed` that
    /// never settles. Closes need no cap of their own: they are emitted as
    /// sessions and connections end, and the limits bound how many exist.
    pub(super) fn try_push_event(&mut self, ev: WtEvent) -> Result<(), Cow<'static, str>> {
        let is_close = matches!(
            ev,
            WtEvent::SessionClosed { .. } | WtEvent::ConnectionClosed { .. }
        );
        if !is_close && self.events.len() >= MAX_PENDING_EVENTS {
            return Err("E_QUEUE_FULL: event queue item cap reached".into());
        }
        let reservation = match &ev {
            WtEvent::Datagram {
                conn,
                session_id,
                data,
            } => self
                .governor
                .reserve_event_bytes(*conn, *session_id, None, Self::datagram_event_charge(data))
                .map(Some),
            WtEvent::StreamData {
                conn,
                stream,
                fin,
                data,
            } => match self.stream_sessions.get(stream) {
                Some(&session_id) => self
                    .governor
                    .reserve_event_bytes(
                        *conn,
                        session_id,
                        Some(*stream),
                        Self::stream_event_charge(data, *fin),
                    )
                    .map(Some),
                None => Err("E_INTERNAL: stream data for a stream without a session".into()),
            },
            WtEvent::Connected { .. }
            | WtEvent::SessionEstablished { .. }
            | WtEvent::ConnectionClosed { .. }
            | WtEvent::StreamOpened { .. }
            | WtEvent::StreamReset { .. }
            | WtEvent::StreamStopped { .. }
            | WtEvent::StreamFinished { .. }
            | WtEvent::SessionClosed { .. }
            | WtEvent::SessionDraining { .. } => Ok(None),
        };
        match reservation {
            Ok(host_reservation) => {
                self.events.push_back(ev);
                self.event_reservations.push_back(host_reservation);
                Ok(())
            }
            Err(err) => Err(err),
        }
    }

    pub(super) fn push_event(&mut self, ev: WtEvent) {
        if let Err(err) = self.try_push_event(ev) {
            self.set_last_error(err);
        }
    }

    // Exception (P1, proposal-p4 4.61): this, `next_timeout_ms`,
    // `handle_timeout` and `read_streams` scan every connection or stream per
    // call. Spec 3.16 deferred them until measured; the browser engine
    // typically holds one connection, and a readable set or timer heap would
    // change event ordering in the sans-IO engine (CONNECT-last reads). Expires
    // on a WASM server-mode benchmark with more than about 16 connections, or a
    // profile attributing poll time to these scans.
    pub fn poll_transmits(&mut self, now: Instant, out: &mut Vec<(Vec<u8>, SocketAddr)>) {
        self.poll_transmits_into(now, |packet, destination| {
            out.push((packet.to_vec(), destination));
        });
    }

    /// [`Self::poll_transmits`], handing each packet to `sink` straight from
    /// the endpoint's scratch buffer instead of owning a copy of it.
    pub fn poll_transmits_into(&mut self, now: Instant, mut sink: impl FnMut(&[u8], SocketAddr)) {
        self.note_now(now);
        // While NST flush is pending, drive connections so crypto tickets are
        // emitted even when the UDP loop is quiet after SessionEstablished.
        if self.enable_0rtt && !self.nst_flush_remaining.is_empty() {
            let flush_handles: Vec<ConnectionHandle> =
                self.nst_flush_remaining.keys().copied().collect();
            for h in flush_handles {
                if !self.conns.contains_key(&h) {
                    self.nst_flush_remaining.remove(&h);
                    continue;
                }
                self.drive(h, now);
                if let Some(left) = self.nst_flush_remaining.get_mut(&h) {
                    *left = left.saturating_sub(1);
                    if *left == 0 {
                        self.nst_flush_remaining.remove(&h);
                    }
                }
            }
        }
        // Reap before collecting `endpoint_tx`: the reaper flushes each closed
        // connection's CONNECTION_CLOSE into it.
        self.reap_locally_closed(now);
        for (packet, destination) in self.endpoint_tx.drain(..) {
            sink(&packet, destination);
        }
        let handles: Vec<ConnectionHandle> = self.conns.keys().copied().collect();
        for h in handles {
            // A stream finished or stopped by a public call returned its credit
            // since the last `drive`; send the grant with this flight.
            self.emit_flow_grants(h);
            if let Some(conn) = self.conns.get_mut(&h) {
                drain_conn_transmits(conn, now, &mut self.transmit_scratch, &mut sink);
            }
        }
    }

    /// Milliseconds until the soonest connection timer, or -1 if none.
    // Rescans every connection and session: see the exception on poll_transmits.
    pub fn next_timeout_ms(&mut self) -> f64 {
        let now = Instant::now();
        let mut soonest: Option<Instant> = None;
        for conn in self.conns.values_mut().chain(self.closing.values_mut()) {
            if let Some(t) = conn.poll_timeout() {
                soonest = sooner_deadline(soonest, t);
            }
        }
        // Pending CONNECT / post-accept handshake deadlines (unestablished).
        for s in self.sessions.values() {
            if (s.primary.awaiting_establish()
                || session_less_after_handshake(s.primary.established(), s.active_wt_count()))
                && let Some(t) = s.connect_deadline
            {
                soonest = sooner_deadline(soonest, t);
            }
            for pending in s.pending_client_connects.values() {
                if let Some(t) = pending.deadline {
                    soonest = sooner_deadline(soonest, t);
                }
            }
        }
        next_timeout_value(now, soonest)
    }

    // Drives every stream whatever fired: see the exception on poll_transmits.
    pub fn handle_timeout(&mut self, now: Instant) {
        self.note_now(now);
        self.handle_closing_timeouts(now);
        let handles: Vec<ConnectionHandle> = self.conns.keys().copied().collect();
        for h in &handles {
            if let Some(c) = self.conns.get_mut(h)
                && c.poll_timeout().is_some_and(|t| t <= now)
            {
                c.handle_timeout(now);
            }
        }
        // Fail any session whose post-accept / client CONNECT deadline passed
        // unanswered (releases handshake+session reservations).
        let expired: Vec<ConnectionHandle> = self
            .sessions
            .iter()
            .filter(|(_, s)| connect_deadline_expired(s.primary, s.connect_deadline, now))
            .map(|(h, _)| *h)
            .collect();
        for h in expired {
            if self.is_server {
                self.governor.count_handshake_timed_out();
            }
            self.set_last_error("E_HANDSHAKE_TIMEOUT: WebTransport CONNECT timed out");
            self.fail_session_before_establish(
                h,
                "E_HANDSHAKE_TIMEOUT: WebTransport CONNECT timed out".into(),
            );
        }
        // A connection whose last session ended a grace period ago has no
        // reason left to exist. Close it quietly (code 0, no error): going idle
        // is not a failure, unlike the handshake deadline above.
        let idle: Vec<ConnectionHandle> = self
            .sessions
            .iter()
            .filter(|(h, s)| {
                !self.locally_closed.contains(h)
                    && idle_deadline_expired(
                        s.primary.established(),
                        s.active_wt_count(),
                        s.connect_deadline,
                        now,
                    )
            })
            .map(|(h, _)| *h)
            .collect();
        for h in idle {
            self.close_conn_local(h, 0, b"no active WebTransport session", String::new());
        }
        // Fail secondary client CONNECTs whose deadlines elapsed (session-only).
        let mut expired_pending = Vec::new();
        for (&h, s) in &self.sessions {
            let Some(&conn_id) = self.handle_to_id.get(&h) else {
                continue;
            };
            for (sid, pending) in &s.pending_client_connects {
                if pending.deadline.is_some_and(|d| d <= now) {
                    expired_pending.push((h, conn_id, *sid));
                }
            }
        }
        for (h, conn_id, sid) in expired_pending {
            self.set_last_error("E_HANDSHAKE_TIMEOUT: WebTransport CONNECT timed out");
            self.reset_pending_connect(h, sid, 0);
            self.push_session_closed(
                conn_id,
                u64::from(sid),
                0,
                String::new(),
                "E_HANDSHAKE_TIMEOUT: WebTransport CONNECT timed out".into(),
            );
        }
        self.drive_all(now);
        self.reap_locally_closed(now);
    }

    pub fn poll_event(&mut self) -> Option<WtEvent> {
        let event = self.events.pop_front()?;
        let reservation = self.event_reservations.pop_front().flatten();
        drop(reservation);
        self.resume_waiting_after_capacity_change();
        self.reap_locally_closed(self.last_now);
        Some(event)
    }

    pub fn poll_event_encoded(&mut self) -> Option<Vec<u8>> {
        loop {
            let event = self.events.pop_front()?;
            let token = match self.event_reservations.pop_front().flatten() {
                Some(reservation) => match self.governor.transfer_to_host(reservation) {
                    Ok(token) => Some(token),
                    Err(error) => {
                        // The payload can no longer reach the host (host-token
                        // space exhausted), so silently dropping it would
                        // desync the stream/datagram flow. Fail closed: tear
                        // down the affected connection so the loss surfaces as
                        // a Closed event instead of quiet data corruption.
                        self.set_last_error(error.clone());
                        let conn = event.conn();
                        if self.id_to_handle.contains_key(&conn) {
                            self.close_conn_with_detail(
                                conn,
                                H3_INTERNAL_ERROR,
                                b"host reservation token space exhausted",
                                error,
                                Instant::now(),
                            );
                        } else {
                            // Connection state is already gone; still surface
                            // the dropped payload rather than staying silent.
                            self.push_event(WtEvent::ConnectionClosed {
                                conn,
                                code: H3_INTERNAL_ERROR,
                                detail: error,
                            });
                        }
                        self.resume_waiting_after_capacity_change();
                        self.reap_locally_closed(self.last_now);
                        continue;
                    }
                },
                None => None,
            };
            self.resume_waiting_after_capacity_change();
            self.reap_locally_closed(self.last_now);
            return Some(event.encode_with_host_token(token));
        }
    }
}

/// Hand `conn`'s transmits to `sink` from the endpoint's `scratch`.
pub(super) fn drain_conn_transmits(
    conn: &mut Connection,
    now: Instant,
    scratch: &mut Vec<u8>,
    sink: &mut impl FnMut(&[u8], SocketAddr),
) {
    scratch.reserve(conn.current_mtu() as usize);
    loop {
        // quinn-proto writes each packet from offset 0, so the scratch must
        // be empty at every poll_transmit call.
        scratch.clear();
        match conn.poll_transmit(now, 1, scratch) {
            Some(t) => sink(scratch, t.destination),
            None => break,
        }
    }
}

/// A sink that keeps each packet in `tx`, sized to the packet rather than the
/// MTU: most transmits (ACKs, probes) are a fraction of it.
pub(super) fn owned_into(
    tx: &mut Vec<(Vec<u8>, SocketAddr)>,
) -> impl FnMut(&[u8], SocketAddr) + '_ {
    move |packet, destination| tx.push((packet.to_vec(), destination))
}
