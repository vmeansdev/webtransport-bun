//! In-flight client CONNECTION_CLOSE drain tracking for clean process exit.

use crate::CLIENT_RUNTIME;
use napi_derive::napi;
use once_cell::sync::Lazy;
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// Client sessions this process closed, kept until their close has reached
/// the wire. The close goes out on the client runtime's thread, so a process
/// that exits straight after `close()` would kill it with the close still
/// queued and leave the session open on the server until its idle timeout.
/// [`flush_client_closes`] lets the JavaScript layer wait for it. Entries are
/// recorded synchronously inside `close()`, so a flush that runs right after it
/// always sees them; each one is retired by its own watcher, so the list never
/// keeps a connection (and its UDP socket) past [`CLOSE_IN_FLIGHT_LIMIT`].
static CLOSING_CONNECTIONS: Lazy<Mutex<Vec<ClosingConnection>>> =
    Lazy::new(|| Mutex::new(Vec::new()));

/// How long a closing connection is waited for at most. A pooled session's
/// close leaves its shared connection open, so its entry simply ages out.
pub(super) const CLOSE_IN_FLIGHT_LIMIT: Duration = Duration::from_millis(3_500);

pub(crate) type ClientEndpoint = wtransport::Endpoint<wtransport::endpoint::endpoint_side::Client>;

/// What tells a closing session's close has been sent.
enum CloseWitness {
    /// The connect's own endpoint. It counts a connection until the
    /// connection has sent CONNECTION_CLOSE and drained (quinn's documented
    /// signal for "peers were told"), so none open means the close is out.
    Endpoint(Arc<ClientEndpoint>),
    /// A pooled connection other sessions share. Closing one session leaves
    /// it open, so only its end for another reason settles the entry early.
    Shared(wtransport::Connection),
}

struct ClosingConnection {
    since: std::time::Instant,
    witness: CloseWitness,
}

impl ClosingConnection {
    fn close_sent(&self) -> bool {
        match &self.witness {
            CloseWitness::Endpoint(endpoint) => endpoint.open_connections() == 0,
            // Exception (T4): closing one pooled session leaves the shared
            // connection open, so this never settles for it: the entry ages
            // out at CLOSE_IN_FLIGHT_LIMIT and an exit flush right after it
            // waits its whole timeout. Recording it still lets the flush wait
            // for a close frame when the shared connection does end; the
            // maintainer kept that (proposal-p4 4.8, 2026-12-18). Expires if
            // the pool gains a per-session close witness or the exit wait for
            // pooled clients becomes a reported problem.
            CloseWitness::Shared(conn) => matches!(
                conn.quic_connection().close_reason(),
                Some(reason) if !matches!(reason, wtransport::quinn::ConnectionError::LocallyClosed)
            ),
        }
    }
}

fn pending_closes(entries: &mut Vec<ClosingConnection>) -> usize {
    entries.retain(|entry| entry.since.elapsed() < CLOSE_IN_FLIGHT_LIMIT && !entry.close_sent());
    entries.len()
}

pub(super) fn prune_closing_connections() -> usize {
    let mut entries = CLOSING_CONNECTIONS
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    pending_closes(&mut entries)
}

/// Records a closing session and starts the watcher that retires it once the
/// close is out or [`CLOSE_IN_FLIGHT_LIMIT`] passes, whichever is first.
pub(super) fn note_closing_connection(
    conn: &wtransport::Connection,
    endpoint: Option<&Arc<ClientEndpoint>>,
) {
    let since = std::time::Instant::now();
    let witness = match endpoint {
        Some(endpoint) => CloseWitness::Endpoint(Arc::clone(endpoint)),
        None => CloseWitness::Shared(conn.clone()),
    };
    let idle = match &witness {
        CloseWitness::Endpoint(endpoint) => Some(Arc::clone(endpoint)),
        CloseWitness::Shared(_) => None,
    };
    CLOSING_CONNECTIONS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .push(ClosingConnection { since, witness });
    let deadline = tokio::time::Instant::from_std(since + CLOSE_IN_FLIGHT_LIMIT);
    CLIENT_RUNTIME.spawn(async move {
        match idle {
            Some(endpoint) => {
                let _ = tokio::time::timeout_at(deadline, endpoint.wait_idle()).await;
            }
            None => tokio::time::sleep_until(deadline).await,
        }
        prune_closing_connections();
    });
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
        prune_closing_connections,
        Duration::from_millis(u64::from(timeout_ms)),
    );
    u32::try_from(left).unwrap_or(u32::MAX)
}
