//! Torn-down connections quinn still holds through their closing or draining
//! period, and handing a finished connection back to quinn's endpoint.

use super::*;

impl WtEndpoint {
    /// Forward a connection's endpoint events and make sure quinn's endpoint
    /// forgets it (CID index, slab slot), exactly once: the `Some` guard stops a
    /// repeat from hitting a reused slot. The returned ConnectionEvent has no
    /// recipient any more.
    pub(super) fn retire_quinn_connection(&mut self, h: ConnectionHandle, mut conn: Connection) {
        let mut drained = false;
        while let Some(ev) = conn.poll_endpoint_events() {
            drained = ev.is_drained();
            let _ = self.inner.handle_event(h, ev);
            if drained {
                break;
            }
        }
        if !drained {
            let _ = self.inner.handle_event(h, EndpointEvent::drained());
        }
    }

    /// Send what a closing connection queued (its CONNECTION_CLOSE, repeated
    /// for each packet the peer still sends) and retire it once quinn reports
    /// it drained.
    pub(super) fn service_closing(&mut self, h: ConnectionHandle, now: Instant) {
        let Some(conn) = self.closing.get_mut(&h) else {
            return;
        };
        drain_conn_transmits(
            conn,
            now,
            &mut self.transmit_scratch,
            &mut owned_into(&mut self.endpoint_tx),
        );
        while conn.poll().is_some() {}
        if conn.is_drained() {
            self.retire_closing(h);
        }
    }

    fn retire_closing(&mut self, h: ConnectionHandle) {
        self.closing_seq.remove(&h);
        if let Some(conn) = self.closing.remove(&h) {
            self.retire_quinn_connection(h, conn);
        }
    }

    /// Hold at most `maxSessions + maxHandshakesInFlight` closing connections,
    /// retiring the oldest first. A retired one no longer repeats its close,
    /// so a late peer packet gets a stateless reset instead.
    pub(super) fn bound_closing(&mut self) {
        let limits = self.governor.limits();
        let cap = limits
            .max_sessions
            .saturating_add(limits.max_handshakes_in_flight);
        while self.closing.len() > cap {
            let Some(oldest) = self
                .closing_seq
                .iter()
                .min_by_key(|(_, seq)| **seq)
                .map(|(h, _)| *h)
            else {
                break;
            };
            self.retire_closing(oldest);
        }
    }

    /// Retire every closing connection at once (endpoint shutdown).
    pub(super) fn retire_all_closing(&mut self) {
        self.closing_seq.clear();
        let closing: Vec<(ConnectionHandle, Connection)> = self.closing.drain().collect();
        for (h, conn) in closing {
            self.retire_quinn_connection(h, conn);
        }
    }

    /// Fire the expired timers of closing connections and retire those that
    /// drained.
    pub(super) fn handle_closing_timeouts(&mut self, now: Instant) {
        let closing: Vec<ConnectionHandle> = self.closing.keys().copied().collect();
        for h in closing {
            if let Some(c) = self.closing.get_mut(&h)
                && c.poll_timeout().is_some_and(|t| t <= now)
            {
                c.handle_timeout(now);
            }
            self.service_closing(h, now);
        }
    }
}
