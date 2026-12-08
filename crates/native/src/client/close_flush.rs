//! In-flight client CONNECTION_CLOSE drain tracking for clean process exit.

use napi_derive::napi;
use once_cell::sync::Lazy;
use std::sync::Mutex;
use std::time::Duration;

pub(super) static CLOSING_CONNECTIONS: Lazy<
    Mutex<Vec<(std::time::Instant, wtransport::Connection)>>,
> = Lazy::new(|| Mutex::new(Vec::new()));

/// How long a closing connection is waited for at most. A pooled session's
/// close leaves its shared connection open, so its entry simply ages out.
pub(super) const CLOSE_IN_FLIGHT_LIMIT: Duration = Duration::from_millis(3_500);

/// Whether a closing connection has told the peer: it sent CONNECTION_CLOSE,
/// or the connection already ended for another reason (peer close, timeout),
/// so there is nothing left to send.
pub(super) fn close_reached_peer(conn: &wtransport::Connection) -> bool {
    let quic = conn.quic_connection();
    if quic.stats().frame_tx.connection_close > 0 {
        return true;
    }
    matches!(
        quic.close_reason(),
        Some(reason) if !matches!(reason, wtransport::quinn::ConnectionError::LocallyClosed)
    )
}

pub(super) fn pending_closes(
    entries: &mut Vec<(std::time::Instant, wtransport::Connection)>,
    done: impl Fn(&wtransport::Connection) -> bool,
) -> usize {
    entries.retain(|(since, conn)| since.elapsed() < CLOSE_IN_FLIGHT_LIMIT && !done(conn));
    entries.len()
}

pub(super) fn note_closing_connection(conn: &wtransport::Connection) {
    let mut entries = CLOSING_CONNECTIONS
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    pending_closes(&mut entries, close_reached_peer);
    entries.push((std::time::Instant::now(), conn.clone()));
}

/// Polls `pending` until it reports zero or `timeout` passes; returns the
/// last count.
pub(super) fn wait_until_drained(pending: impl Fn() -> usize, timeout: Duration) -> usize {
    let deadline = std::time::Instant::now() + timeout;
    loop {
        let n = pending();
        if n == 0 || std::time::Instant::now() >= deadline {
            return n;
        }
        std::thread::sleep(Duration::from_millis(1));
    }
}

/// Blocks the calling thread until every client session this process closed
/// has sent its CONNECTION_CLOSE, or `timeout_ms` passes. Returns how many had
/// not. Called from a process `exit` handler, where nothing can await.
#[napi]
pub fn flush_client_closes(timeout_ms: u32) -> u32 {
    let left = wait_until_drained(
        || {
            let mut entries = CLOSING_CONNECTIONS
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            pending_closes(&mut entries, close_reached_peer)
        },
        Duration::from_millis(u64::from(timeout_ms)),
    );
    u32::try_from(left).unwrap_or(u32::MAX)
}
