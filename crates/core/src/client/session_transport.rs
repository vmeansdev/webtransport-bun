//! A client session's connection and endpoint, released when the session ends.

use super::ClientEndpoint;
use std::sync::Arc;
use tokio::sync::watch;

/// A session's connection and the endpoint it was dialled from (none for a
/// pooled connection). Released when the session ends rather than when
/// JavaScript drops the handle, so a closed session hands its UDP socket back
/// without waiting for a garbage collection.
#[derive(Default)]
pub struct SessionTransport {
    slot: std::sync::Mutex<Option<(wtransport::Connection, Option<Arc<ClientEndpoint>>)>>,
}

impl SessionTransport {
    pub(super) fn new(conn: wtransport::Connection, endpoint: Option<Arc<ClientEndpoint>>) -> Self {
        Self {
            slot: std::sync::Mutex::new(Some((conn, endpoint))),
        }
    }

    pub(super) fn get(&self) -> Option<(wtransport::Connection, Option<Arc<ClientEndpoint>>)> {
        self.slot.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    pub fn conn(&self) -> Option<wtransport::Connection> {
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
