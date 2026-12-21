//! Local/protocol connection close, budget release, and session-closed event emission.

use super::*;

impl WtEndpoint {
    pub(super) fn push_session_closed(
        &mut self,
        conn: u32,
        session_id: u64,
        code: u32,
        reason: String,
        detail: String,
    ) {
        self.session_closed_count = self.session_closed_count.saturating_add(1);
        self.push_event(WtEvent::SessionClosed {
            conn,
            session_id,
            code,
            reason,
            detail,
        });
    }

    pub fn close_conn(&mut self, conn_id: u32, code: u32, reason: &[u8], now: Instant) {
        self.close_conn_with_detail(conn_id, code, reason, String::new(), now);
    }

    /// `close_conn` for a close the engine itself decided on: `detail` is the
    /// diagnostic carried by the `ConnectionClosed` event.
    pub(super) fn close_conn_with_detail(
        &mut self,
        conn_id: u32,
        code: u32,
        reason: &[u8],
        detail: String,
        now: Instant,
    ) {
        self.note_now(now);
        let Some(&h) = self.id_to_handle.get(&conn_id) else {
            return;
        };
        if let Some(c) = self.conns.get_mut(&h) {
            c.close(now, VarInt::from_u32(code), Bytes::copy_from_slice(reason));
        }
        self.push_event(WtEvent::ConnectionClosed {
            conn: conn_id,
            code,
            detail,
        });
        // Flush the CONNECTION_CLOSE frame, then drop the engine's state; quinn
        // keeps only the connection itself through its closing period (see
        // `closing`), so a late packet from the peer gets the close again.
        self.flush_conn_transmits(h, now);
        self.cleanup_connection(h, now);
    }

    /// Close every connection (endpoint shutdown). Callers should pump
    /// transmits afterwards so the CONNECTION_CLOSE frames reach the wire.
    pub fn close_all(&mut self, code: u32, reason: &[u8], now: Instant) {
        let ids: Vec<u32> = self.id_to_handle.keys().copied().collect();
        for id in ids {
            self.close_conn(id, code, reason, now);
        }
        // Each close frame is in `endpoint_tx` already; a shut-down endpoint
        // answers nothing more.
        self.retire_all_closing();
        self.rate_limiter.clear();
    }

    /// Drain a single connection's pending transmits into `endpoint_tx` (used
    /// on the close path, where the connection is about to be dropped).
    pub(super) fn flush_conn_transmits(&mut self, h: ConnectionHandle, now: Instant) {
        if let Some(conn) = self.conns.get_mut(&h) {
            drain_conn_transmits(
                conn,
                now,
                &mut self.transmit_scratch,
                &mut owned_into(&mut self.endpoint_tx),
            );
        }
    }

    pub(super) fn close_conn_protocol_error(
        &mut self,
        h: ConnectionHandle,
        code: u32,
        reason: &[u8],
    ) {
        let detail = format!("E_PROTOCOL: {}", String::from_utf8_lossy(reason));
        self.close_conn_local(h, code, reason, detail);
    }

    /// `close_conn_protocol_error` with an explicit `ConnectionClosed.detail`
    /// (empty for a quiet close that is not a failure).
    pub(super) fn close_conn_local(
        &mut self,
        h: ConnectionHandle,
        code: u32,
        reason: &[u8],
        detail: String,
    ) {
        let known = self.handle_to_id.contains_key(&h) || self.conns.contains_key(&h);
        if known
            && self.locally_closed.insert(h)
            && let Some(&id) = self.handle_to_id.get(&h)
        {
            self.push_event(WtEvent::ConnectionClosed {
                conn: id,
                code,
                detail,
            });
        }
        if let Some(c) = self.conns.get_mut(&h) {
            c.close(
                self.last_now,
                VarInt::from_u32(code),
                Bytes::copy_from_slice(reason),
            );
        }
        self.release_connection_budget(h);
    }

    /// Release this connection's governor byte-budget NOW, without touching
    /// its state machine: quinn owns the connection until it surfaces
    /// `ConnectionLost`, but a burst of error-closes must not pin budget that
    /// admission decisions are made against across that window. Reservations
    /// release exactly once on drop, so the eventual `cleanup_connection` is a
    /// budget no-op. Rate-limiter connection counts are deliberately NOT
    /// released here — the connection still exists until quinn retires it, and
    /// freeing its per-host slot early would over-admit.
    pub(super) fn release_connection_budget(&mut self, h: ConnectionHandle) {
        self.handshake_reservations.remove(&h);
        self.session_reservations.remove(&h);
        let stream_index = &self.stream_index;
        let stream_reservations = &mut self.stream_reservations;
        for (handle, &(sh, _)) in stream_index.iter() {
            if sh == h {
                stream_reservations.remove(handle);
            }
        }
    }
}
