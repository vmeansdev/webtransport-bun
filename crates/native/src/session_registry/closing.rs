//! Sessions the application closed whose close may still be on its way out.
//!
//! A closed session leaves the registry at once, so server shutdown cannot
//! find it there. Shutdown closes the endpoint, and with it every connection
//! with 3993; a close capsule still in flight would lose to that. Shutdown
//! waits here for those capsules instead of for the sessions to end, which can
//! take as long as the peer takes to close its connection.

use dashmap::DashMap;
use once_cell::sync::Lazy;
use std::time::Duration;
use wtransport::Connection;

static CLOSING: Lazy<DashMap<String, (u64, Connection)>> = Lazy::new(DashMap::new);

/// Longest shutdown waits for any one close: wtransport's own flush timeout.
const MAX_FLUSH_WAIT: Duration = Duration::from_secs(3);
/// The peer's acknowledgement delay a flush wait allows for (QUIC's default
/// `max_ack_delay`).
const PEER_ACK_DELAY: Duration = Duration::from_millis(25);

pub(super) fn track(session_id: &str, owner_server_id: u64, conn: Connection) {
    CLOSING.insert(session_id.to_string(), (owner_server_id, conn));
}

pub(super) fn forget(session_id: &str) {
    CLOSING.remove(session_id);
}

/// How long to wait for a close capsule's acknowledgement on a path with this
/// round-trip time. A live peer answers well within it; a gone one cannot be
/// told apart from a slow one, so this is all the wait a dead peer costs.
pub(crate) fn flush_wait(rtt: Duration) -> Duration {
    (rtt * 2 + PEER_ACK_DELAY).min(MAX_FLUSH_WAIT)
}

/// Waits until every close this server's application made is out, each for at
/// most [`flush_wait`] of its connection's round-trip time.
pub async fn wait_for_owner_closes(owner_server_id: u64) {
    let pending: Vec<Connection> = CLOSING
        .iter()
        .filter(|entry| entry.value().0 == owner_server_id)
        .map(|entry| entry.value().1.clone())
        .collect();
    // One shared clock: awaited in turn, the waits still end by the latest
    // deadline rather than adding up.
    let started = tokio::time::Instant::now();
    for conn in pending {
        let deadline = started + flush_wait(conn.rtt());
        let _ = tokio::time::timeout_at(deadline, conn.session_ended()).await;
    }
}
