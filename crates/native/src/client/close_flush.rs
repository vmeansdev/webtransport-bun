//! In-flight client CONNECTION_CLOSE drain tracking for clean process exit.

use crate::CLIENT_RUNTIME;
use napi_derive::napi;
use once_cell::sync::Lazy;
use std::sync::atomic::{AtomicBool, Ordering};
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

/// How long a closing connection is waited for at most.
pub(super) const CLOSE_IN_FLIGHT_LIMIT: Duration = Duration::from_millis(3_500);

pub(crate) type ClientEndpoint = wtransport::Endpoint<wtransport::endpoint::endpoint_side::Client>;

/// What tells a closing session's close has been sent. Each connect has its
/// own connection, pooled or not, so each witness answers for its own
/// session only.
enum CloseWitness {
    /// The connect's own endpoint. It counts a connection until the
    /// connection has sent CONNECTION_CLOSE and drained (quinn's documented
    /// signal for "peers were told"), so none open means the close is out.
    Endpoint(Arc<ClientEndpoint>),
    /// A pooled connect. Its endpoint also carries other sessions'
    /// connections, so its count says nothing about this one: the flag is
    /// set once this session's close capsule is written and acknowledged
    /// (or its flush gave up), or its connection ended for another reason.
    SessionEnded(Arc<AtomicBool>),
}

struct ClosingConnection {
    since: std::time::Instant,
    witness: CloseWitness,
}

impl ClosingConnection {
    fn close_sent(&self) -> bool {
        match &self.witness {
            CloseWitness::Endpoint(endpoint) => endpoint.open_connections() == 0,
            CloseWitness::SessionEnded(ended) => ended.load(Ordering::Acquire),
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

type Watch = std::pin::Pin<Box<dyn Future<Output = ()> + Send>>;

/// A closing session's entry and the watch that ends once its close is out or
/// at `deadline`, whichever is first.
fn closing_entry(
    conn: &wtransport::Connection,
    endpoint: Option<&Arc<ClientEndpoint>>,
    since: std::time::Instant,
) -> (ClosingConnection, Watch) {
    let deadline = tokio::time::Instant::from_std(since + CLOSE_IN_FLIGHT_LIMIT);
    let (witness, watch): (_, Watch) = match endpoint {
        Some(endpoint) => {
            let idle = Arc::clone(endpoint);
            let watch = async move {
                let _ = tokio::time::timeout_at(deadline, idle.wait_idle()).await;
            };
            (
                CloseWitness::Endpoint(Arc::clone(endpoint)),
                Box::pin(watch),
            )
        }
        None => {
            let ended = Arc::new(AtomicBool::new(false));
            let (conn, flag) = (conn.clone(), Arc::clone(&ended));
            let watch = async move {
                if tokio::time::timeout_at(deadline, conn.session_ended())
                    .await
                    .is_ok()
                {
                    flag.store(true, Ordering::Release);
                }
            };
            (CloseWitness::SessionEnded(ended), Box::pin(watch))
        }
    };
    (ClosingConnection { since, witness }, watch)
}

/// Records a closing session and starts the watcher that retires it once the
/// close is out or [`CLOSE_IN_FLIGHT_LIMIT`] passes, whichever is first.
pub(super) fn note_closing_connection(
    conn: &wtransport::Connection,
    endpoint: Option<&Arc<ClientEndpoint>>,
) {
    let (entry, watch) = closing_entry(conn, endpoint, std::time::Instant::now());
    CLOSING_CONNECTIONS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .push(entry);
    CLIENT_RUNTIME.spawn(async move {
        watch.await;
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

#[cfg(test)]
#[path = "close_flush_tests.rs"]
mod tests;
