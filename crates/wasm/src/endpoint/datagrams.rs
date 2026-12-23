//! WebTransport H3 datagram framing, receive drain, and send path.

use super::*;

impl WtEndpoint {
    /// The session a datagram is for and its payload, still inside `dg`: it
    /// is copied out only once the checks below keep it.
    pub(super) fn datagram_payload_for_session<'a>(
        session: &Session,
        dg: &'a [u8],
    ) -> Option<(u64, &'a [u8])> {
        let (qsid, payload) = h3::unwrap_datagram(dg)?;
        let sid = session.session_for_qsid(qsid)?;
        Some((u64::from(sid), payload))
    }

    pub(super) fn drain_datagrams(&mut self, h: ConnectionHandle, now: Instant) {
        let Some(&id) = self.handle_to_id.get(&h) else {
            return;
        };
        loop {
            if !self.has_event_slot_capacity(1) {
                self.enqueue_capacity_waiter(h);
                return;
            }
            if self.governor.available_global_event_bytes() == 0 {
                self.enqueue_capacity_waiter(h);
                return;
            }
            // A server stops pulling once its session cannot take another
            // `maxDatagramSize` datagram, as native does: the rest wait in
            // quinn's receive buffer until the application reads. Which session
            // a datagram is for is known only after reading it, so a connection
            // carrying several sessions stops only when all of them are full; a
            // datagram for a full one read while a sibling has room is dropped
            // below rather than left to stall the sibling.
            if self.is_server && self.every_session_datagram_ingest_full(h, id) {
                self.enqueue_capacity_waiter(h);
                return;
            }
            let dg = match self.conns.get_mut(&h) {
                Some(c) => c.datagrams().recv(),
                None => return,
            };
            let Some(dg) = dg else { break };
            // Demux by quarter-session-id: only deliver datagrams that map to a
            // live WT session on this connection (isolation between sessions).
            // One for no live session (it ended, or never existed) is dropped
            // and counted.
            let Some((session_id, payload)) = self
                .sessions
                .get(&h)
                .and_then(|session| Self::datagram_payload_for_session(session, &dg))
            else {
                self.governor.count_datagram_dropped();
                continue;
            };
            // Over the per-IP ingress rate: drop this datagram and keep the
            // connection, as native does. The limiter already counted it
            // (`rateLimitedDatagramIngressCount`). Any other limiter error
            // (missing ownership) still fails the connection closed.
            if self.is_server {
                if let Err(err) =
                    self.rate_limiter
                        .check_connection(now, id, RateLimitDimension::DatagramIngress)
                {
                    self.set_last_error(err.message());
                    if err.is_rate_limited() {
                        self.count_session_datagram_dropped(h, session_id);
                        continue;
                    }
                    self.close_conn_local(
                        h,
                        0,
                        b"rate limiter unavailable",
                        "E_INTERNAL: rate limiter unavailable".into(),
                    );
                    break;
                }
                // Larger than this server's `maxDatagramSize`: drop and count
                // it, after the rate check, as native does.
                if payload.len() > self.governor.limits().max_datagram_size {
                    self.governor.count_datagram_dropped_too_large();
                    self.count_session_datagram_dropped(h, session_id);
                    continue;
                }
            }
            if let Err(err) = self.try_push_event(WtEvent::Datagram {
                conn: id,
                session_id,
                data: payload.to_vec(),
            }) {
                // Does not fit the queued-byte budget (the event-slot cap is
                // checked at the top of the loop, so it cannot be the cause):
                // drop and count it, like native; the connection and its
                // sessions stay up.
                self.set_last_error(err);
                self.governor.count_datagram_dropped();
                self.count_session_datagram_dropped(h, session_id);
            }
        }
    }

    /// The last session on a connection ended: the datagrams still waiting in
    /// quinn's receive buffer are for it and will never be delivered. Drop
    /// them uncounted, as native does when the connection goes with its
    /// session; one that arrives later is counted as for no live session.
    pub(super) fn discard_unread_datagrams(&mut self, h: ConnectionHandle) {
        let no_live_session = self
            .sessions
            .get(&h)
            .is_some_and(|s| s.live_connect_streams().next().is_none());
        if !no_live_session {
            return;
        }
        if let Some(conn) = self.conns.get_mut(&h) {
            while conn.datagrams().recv().is_some() {}
        }
    }

    /// Give the governor the datagrams quinn has evicted from this
    /// connection's full receive buffer since the last call. Runs for every
    /// connection when a snapshot is taken and once more at teardown, so the
    /// count is live and outlives the connection.
    pub(super) fn count_datagram_evictions(&mut self, h: ConnectionHandle) {
        let (Some(conn), Some(session)) = (self.conns.get(&h), self.sessions.get_mut(&h)) else {
            return;
        };
        Self::fold_datagram_evictions(&self.governor, conn, session);
    }

    pub(super) fn count_all_datagram_evictions(&mut self) {
        for (h, conn) in &self.conns {
            if let Some(session) = self.sessions.get_mut(h) {
                Self::fold_datagram_evictions(&self.governor, conn, session);
            }
        }
    }

    fn fold_datagram_evictions(
        governor: &Governor,
        conn: &quinn_proto::Connection,
        session: &mut Session,
    ) {
        let evicted = conn.stats().datagrams_dropped;
        governor.count_datagrams_dropped_transport_buffer(
            evicted.saturating_sub(session.datagrams_evicted_counted),
        );
        session.datagrams_evicted_counted = evicted;
    }

    fn every_session_datagram_ingest_full(&self, h: ConnectionHandle, conn: u32) -> bool {
        let Some(session) = self.sessions.get(&h) else {
            return false;
        };
        let mut live = session.live_connect_streams().peekable();
        live.peek().is_some()
            && live.all(|sid| {
                self.governor
                    .session_datagram_ingest_full(conn, u64::from(sid))
            })
    }

    fn count_session_datagram_dropped(&mut self, h: ConnectionHandle, session_id: u64) {
        if let Some(s) = self.sessions.get_mut(&h) {
            *s.datagrams_dropped.entry(session_id).or_default() += 1;
        }
    }

    /// Send a WebTransport datagram on the given session's CONNECT context.
    ///
    /// Like native, the payload must fit the session's and the endpoint's
    /// queued-byte budgets at the moment of sending; it holds no reservation
    /// past this call. When it does not fit the call fails with
    /// `DATAGRAM_BUDGET_FULL` so the host can wait for capacity.
    pub fn send_datagram(&mut self, conn_id: u32, session_id: u64, payload: &[u8]) -> bool {
        if datagram_payload_exceeds_caps(
            payload.len(),
            self.governor.limits().max_datagram_size,
            self.max_datagram_size(conn_id, session_id),
        ) {
            self.set_last_error("E_LIMIT_EXCEEDED: maxDatagramSize exceeded");
            return false;
        }
        self.send_datagram_framed(conn_id, session_id, payload)
    }

    /// Frame + quinn send without the application-size pre-check (test-only).
    /// Used to exercise `SendDatagramError::TooLarge` / queue-full arms that the
    /// production pre-check otherwise makes unreachable.
    #[cfg(test)]
    pub(crate) fn send_datagram_unchecked_size(
        &mut self,
        conn_id: u32,
        session_id: u64,
        payload: &[u8],
    ) -> bool {
        self.send_datagram_framed(conn_id, session_id, payload)
    }

    pub(super) fn send_datagram_framed(
        &mut self,
        conn_id: u32,
        session_id: u64,
        payload: &[u8],
    ) -> bool {
        let Some(&h) = self.id_to_handle.get(&conn_id) else {
            self.set_last_error("E_SESSION_CLOSED: unknown connection");
            return false;
        };
        let Some(_connect_stream) = self
            .sessions
            .get(&h)
            .and_then(|s| s.resolve_wt_session(session_id))
        else {
            self.set_last_error("E_SESSION_CLOSED: session not established");
            return false;
        };
        if self
            .governor
            .available_event_bytes(conn_id, session_id, None)
            < payload.len()
        {
            self.set_last_error(DATAGRAM_BUDGET_FULL);
            return false;
        }
        let framed = h3::wrap_datagram(session_id, payload);
        match self.conns.get_mut(&h) {
            Some(c) => match c.datagrams().send(Bytes::from(framed), true) {
                Ok(_) => true,
                Err(SendDatagramError::TooLarge) => {
                    self.set_last_error("E_LIMIT_EXCEEDED: maxDatagramSize exceeded");
                    false
                }
                // Native reports a peer that never negotiated QUIC datagrams as
                // a closed session: a dead end that waiting never frees up.
                Err(SendDatagramError::UnsupportedByPeer) => {
                    self.set_last_error("E_SESSION_CLOSED: peer does not support datagrams");
                    false
                }
                // Every transport the engine builds enables datagrams, so a
                // local config without them is an engine fault, not a session
                // state the application could act on.
                Err(SendDatagramError::Disabled) => {
                    self.set_last_error("E_INTERNAL: datagrams are disabled locally");
                    false
                }
                // Unreachable while `drop` is true (quinn drops the oldest), and
                // a full queue if it ever were not.
                Err(SendDatagramError::Blocked(_)) => {
                    self.set_last_error("E_QUEUE_FULL: datagram send queue blocked");
                    false
                }
            },
            None => {
                self.set_last_error("E_SESSION_CLOSED: connection missing");
                false
            }
        }
    }

    /// Effective WebTransport application payload cap for the given session.
    /// Quinn reports the full QUIC DATAGRAM payload cap, so remove the encoded
    /// quarter-session-id prefix before exposing it to callers.
    pub fn max_datagram_size(&mut self, conn_id: u32, session_id: u64) -> Option<usize> {
        let configured = self.governor.limits().max_datagram_size;
        let &h = self.id_to_handle.get(&conn_id)?;
        let _ = self.sessions.get(&h)?.resolve_wt_session(session_id)?;
        let context_len = h3::datagram_prefix_len(session_id);
        let transport = self.conns.get_mut(&h)?.datagrams().max_size()?;
        Some(configured.min(transport.saturating_sub(context_len)))
    }
}
