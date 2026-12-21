//! A client session's connection and endpoint, released when the session ends.

use super::ClientEndpoint;
use std::sync::Arc;
use tokio::sync::watch;

/// How long after a session ended its streams wait for the QUIC connection to
/// close before they let go of it anyway. A local close flushes its capsule
/// for up to 3 s and then waits up to 1 s for the peer's close.
pub(super) const CONNECTION_GONE_WAIT: std::time::Duration = std::time::Duration::from_secs(5);

/// Set once a session's QUIC connection has closed, after which nothing a
/// stream handle drops can reach the wire. Stream handles keep the connection
/// (each quinn stream owns a reference to it), so the session's streams are
/// released only then: earlier, a dropped stream would send its FIN or
/// STOP_SENDING ahead of the session's close.
pub(super) struct ConnectionGone(watch::Sender<bool>);

impl ConnectionGone {
    pub(super) fn pending() -> Self {
        Self(watch::channel(false).0)
    }

    pub(super) fn mark(&self) {
        self.0.send_replace(true);
    }

    pub(super) async fn wait(&self) {
        let _ = self.0.subscribe().wait_for(|gone| *gone).await;
    }
}

impl Default for ConnectionGone {
    /// A handle with no connection has nothing to wait for.
    fn default() -> Self {
        Self(watch::channel(true).0)
    }
}

/// A session's connection and the endpoint it was dialled from (none for a
/// pooled connection). Released when the session ends rather than when
/// JavaScript drops the handle, so a closed session hands its UDP socket back
/// without waiting for a garbage collection.
#[derive(Default)]
pub(super) struct SessionTransport {
    slot: std::sync::Mutex<Option<(wtransport::Connection, Option<Arc<ClientEndpoint>>)>>,
    pub(super) gone: ConnectionGone,
}

impl SessionTransport {
    pub(super) fn new(conn: wtransport::Connection, endpoint: Option<Arc<ClientEndpoint>>) -> Self {
        Self {
            slot: std::sync::Mutex::new(Some((conn, endpoint))),
            gone: ConnectionGone::pending(),
        }
    }

    pub(super) fn get(&self) -> Option<(wtransport::Connection, Option<Arc<ClientEndpoint>>)> {
        self.slot.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    pub(super) fn conn(&self) -> Option<wtransport::Connection> {
        self.get().map(|(conn, _)| conn)
    }

    /// The largest datagram payload the path carries now; `None` when the
    /// session has no connection or its peer takes no datagrams.
    pub(super) fn max_datagram_size(&self) -> Option<usize> {
        let slot = self.slot.lock().unwrap_or_else(|e| e.into_inner());
        slot.as_ref()?.0.max_datagram_size()
    }

    pub(super) fn release(&self) {
        self.slot.lock().unwrap_or_else(|e| e.into_inner()).take();
    }
}

/// `next`, or `None` once `ended` turns true (or its sender is gone).
pub(super) async fn until_ended<T>(
    ended: &mut watch::Receiver<bool>,
    next: impl std::future::Future<Output = Option<T>>,
) -> Option<T> {
    tokio::select! {
        biased;
        _ = ended.wait_for(|ended| *ended) => None,
        item = next => item,
    }
}
