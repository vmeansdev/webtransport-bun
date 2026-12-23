//! How a client session ends: once, in order, whether its task finished or
//! panicked.

use super::{
    ClientMetrics, ClientSessionClosed, SessionTransport,
    settle_client_receive_accounting_after_close,
};
use crate::client_stream::CONNECTION_GONE_WAIT;
use crate::panic_guard::{panic_owner, panic_point};
use crate::session_registry::ClosedWith;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use tokio::sync::{Mutex as TokioMutex, Notify, mpsc, oneshot, watch};

/// Everything the end of a session has to settle. The session task borrows it,
/// so it outlives a panic in there.
pub(super) struct ClientTerminal<F> {
    pub(super) id: String,
    pub(super) conn: wtransport::Connection,
    pub(super) transport: Arc<SessionTransport>,
    pub(super) ended: watch::Sender<bool>,
    pub(super) datagrams: Arc<TokioMutex<mpsc::Receiver<bytes::Bytes>>>,
    pub(super) metrics: Arc<ClientMetrics>,
    pub(super) closed: Arc<AtomicBool>,
    pub(super) lifecycle_notify: Arc<Notify>,
    /// The close code and reason, once known.
    pub(super) close: Option<(Option<u32>, Option<String>)>,
    /// Tells JavaScript; taken before it runs, so it runs at most once.
    pub(super) on_closed: Option<F>,
}

impl<F: FnOnce(ClientSessionClosed)> ClientTerminal<F> {
    pub(super) async fn settle(&mut self, forwarder_exited: oneshot::Receiver<()>) {
        let owner = panic_owner(&*self.transport);
        panic_point(owner, "before the close is reported");
        let Self {
            id,
            close,
            on_closed,
            ..
        } = self;
        let lifecycle = &self.metrics.stream_budget.lifecycle;
        settle_client_receive_accounting_after_close(
            &self.datagrams,
            &self.metrics,
            &self.closed,
            &self.lifecycle_notify,
            forwarder_exited,
            || {
                let (code, reason) = close.take().unwrap_or_default();
                lifecycle.note_closed_with(ClosedWith {
                    code,
                    reason: reason.clone(),
                });
                if let Some(on_closed) = on_closed.take() {
                    on_closed(ClientSessionClosed {
                        id: std::mem::take(id),
                        code,
                        reason,
                    });
                }
            },
        )
        .await;
        panic_point(owner, "after the close is reported");
        self.ended.send_replace(true);
        self.transport.release();
        let _ = tokio::time::timeout(CONNECTION_GONE_WAIT, self.conn.closed()).await;
        self.metrics.stream_budget.lifecycle.mark_connection_gone();
    }

    /// The session task panicked: close the connection, which the stream
    /// handles keep alive, and settle whatever it had not.
    pub(super) async fn settle_after_panic(&mut self) {
        self.conn
            .close(wtransport::VarInt::from_u32(0), b"panic teardown");
        self.close.get_or_insert_with(|| {
            let reason = "E_INTERNAL: session task panicked";
            (None, Some(reason.to_string()))
        });
        // The forwarder ends with the connection and drains on its own exit.
        let (_, forwarder_exited) = oneshot::channel();
        self.settle(forwarder_exited).await;
    }
}
