//! Sessions the application closed whose close may still be on its way out.
//!
//! A locally closed registry entry holds the connection until transport cleanup.
//! Endpoint shutdown waits for its capsule before sending CONNECTION_CLOSE.

use super::SessionRegistry;
use std::time::Duration;
use wtransport::Connection;

/// Longest shutdown waits for any one close: wtransport's own flush timeout.
const MAX_FLUSH_WAIT: Duration = Duration::from_secs(3);
/// The peer's acknowledgement delay a flush wait allows for (QUIC's default
/// `max_ack_delay`).
const PEER_ACK_DELAY: Duration = Duration::from_millis(25);

/// How long to wait for a close capsule's acknowledgement on a path with this
/// round-trip time. A live peer answers well within it; a gone one cannot be
/// told apart from a slow one, so this is all the wait a dead peer costs.
pub(crate) fn flush_wait(rtt: Duration) -> Duration {
    (rtt * 2 + PEER_ACK_DELAY).min(MAX_FLUSH_WAIT)
}

impl SessionRegistry {
    /// Waits until every close this server's application made is out, each for at
    /// most `flush_wait` of its connection's round-trip time.
    pub async fn wait_for_owner_closes(&self, owner_server_id: u64) {
        // The shutdown signal wakes the accept loop before the N-API caller finishes
        // its sweep. Claim any remaining live entries before taking the flush snapshot.
        self.close_all_for_owner(
            owner_server_id,
            crate::SERVER_CLOSING_CLOSE_CODE,
            crate::SERVER_CLOSING_CLOSE_REASON.as_bytes(),
        );
        let pending: Vec<Connection> = self
            .entries
            .iter()
            .filter(|entry| entry.owner_server_id == owner_server_id && entry.live.is_none())
            .map(|entry| entry.conn.clone())
            .collect();
        // One shared clock: awaited in turn, the waits still end by the latest
        // deadline rather than adding up.
        let started = tokio::time::Instant::now();
        for conn in pending {
            let deadline = started + flush_wait(conn.rtt());
            let _ = tokio::time::timeout_at(deadline, conn.session_ended()).await;
        }
    }
}
