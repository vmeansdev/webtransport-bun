//! How one accepted server session ends, normally or in a panic.

use super::session_counters::SessionCounters;
use crate::close_info::SessionEvent;
use crate::session_registry::ClosedWith;
use crate::{panic_guard, session_registry};
use std::sync::Arc;

/// Owns how one accepted session ends: its counters, its connection and the
/// single `Closed` event JavaScript waits for. [`finish`](Self::finish) is the
/// normal end. Dropped before that, it closes the connection; after a panic it
/// also sends the event, while an aborted task leaves that to the server's
/// `close()`, the only caller that aborts.
pub(super) struct SessionEnd {
    pub(super) conn: wtransport::Connection,
    /// The server, for a test's panic points.
    owner: u64,
    counters: SessionCounters,
    session_metrics: Arc<session_registry::SessionMetrics>,
    events: Option<tokio::sync::mpsc::Sender<SessionEvent>>,
    /// Signalled, or its sender gone, once the server began to close.
    shutdown: tokio::sync::watch::Receiver<()>,
    /// JavaScript was told about this session.
    announced: bool,
    state: EndState,
}

/// How far a session's end has gone. Settled without Finished is a task
/// aborted or panicking while it sent the `Closed` event.
#[derive(Clone, Copy, PartialEq, Eq)]
enum EndState {
    Open,
    /// Counters folded and released.
    Settled,
    /// Settled, and the `Closed` event sent.
    Finished,
}

impl SessionEnd {
    pub(super) fn new(
        conn: wtransport::Connection,
        owner: u64,
        counters: SessionCounters,
        session_metrics: Arc<session_registry::SessionMetrics>,
        events: Option<tokio::sync::mpsc::Sender<SessionEvent>>,
        shutdown: tokio::sync::watch::Receiver<()>,
    ) -> Self {
        Self {
            conn,
            owner,
            counters,
            session_metrics,
            events,
            shutdown,
            announced: false,
            state: EndState::Open,
        }
    }

    /// The event channel, when JavaScript listens, marking the session as
    /// announced: a panic after this still sends its `Closed` event.
    pub(super) fn announce(&mut self) -> Option<&tokio::sync::mpsc::Sender<SessionEvent>> {
        self.announced = self.events.is_some();
        self.events.as_ref()
    }

    /// How the session closed. The server's close ends each connection
    /// locally, and a locally closed connection reports no code or reason:
    /// that session then closed with the pair the peer was sent.
    fn closed_with(&self, code: Option<u32>, reason: Option<String>) -> ClosedWith {
        let swept =
            code.is_none() && reason.is_none() && self.shutdown.has_changed().unwrap_or(true);
        if !swept {
            return ClosedWith { code, reason };
        }
        ClosedWith {
            code: Some(crate::SERVER_CLOSING_CLOSE_CODE),
            reason: Some(crate::SERVER_CLOSING_CLOSE_REASON.to_string()),
        }
    }

    fn closed_event(&self, closed: ClosedWith) -> SessionEvent {
        SessionEvent::Closed {
            id: self.counters.id.to_string(),
            code: closed.code,
            reason: closed.reason,
        }
    }

    fn settle(&mut self, code: Option<u32>, closed: ClosedWith) {
        self.settle_with(code, closed, |conn| {
            Some(conn.quic_connection().stats().datagrams_dropped)
        });
    }

    /// Folds the connection's evictions, if `dropped` can read them, then
    /// records the close and releases the counters whatever it returned.
    fn settle_with(
        &mut self,
        code: Option<u32>,
        closed: ClosedWith,
        dropped: impl FnOnce(&wtransport::Connection) -> Option<u64>,
    ) {
        if self.state != EndState::Open {
            return;
        }
        self.state = EndState::Settled;
        let metrics = &self.counters.metrics;
        // The last read of this connection's evictions: the server total keeps
        // them once the session leaves the registry.
        if let Some(dropped) = dropped(&self.conn) {
            metrics.fold_transport_buffer_drops(
                &self.session_metrics.datagrams_evicted_counted,
                dropped,
            );
        }
        metrics.record_session_close(code);
        self.session_metrics.lifecycle.note_closed_with(closed);
        self.session_metrics.lifecycle.mark_connection_gone();
        self.counters.release();
    }

    /// The end of a task that panicked. A panic inside quinn leaves the
    /// connection's mutex poisoned, so every later quinn call panics too, and a
    /// second panic escaping this drop while it unwinds would abort the
    /// process. Each quinn call is contained on its own: the counters are
    /// released even when the eviction count cannot be read.
    fn settle_after_panic(&mut self) {
        use std::panic::{AssertUnwindSafe, catch_unwind};
        let owner = self.owner;
        let conn = &self.conn;
        // A close that panics leaves nothing to undo.
        let _closed = catch_unwind(AssertUnwindSafe(|| {
            panic_guard::panic_point(owner, "teardown close");
            conn.close(wtransport::VarInt::from_u32(0), b"panic teardown");
        }));
        let closed = self.closed_with(None, None);
        self.settle_with(None, closed, |conn| {
            catch_unwind(AssertUnwindSafe(|| {
                panic_guard::panic_point(owner, "teardown stats");
                conn.quic_connection().stats().datagrams_dropped
            }))
            .ok()
        });
    }

    pub(super) async fn finish(&mut self, code: Option<u32>, reason: Option<String>, label: &str) {
        let closed = self.closed_with(code, reason);
        self.settle(code, closed.clone());
        if let Some(tx) = &self.events
            && tx.send(self.closed_event(closed)).await.is_err()
        {
            crate::process::report!(
                "webtransport-native: {} event dropped for id={} (listener gone)",
                label,
                self.counters.id
            );
        }
        self.state = EndState::Finished;
    }
}

impl Drop for SessionEnd {
    fn drop(&mut self) {
        if self.state == EndState::Finished {
            return;
        }
        if !std::thread::panicking() {
            self.conn.close(
                wtransport::VarInt::from_u32(crate::SERVER_CLOSING_CLOSE_CODE),
                crate::SERVER_CLOSING_CLOSE_REASON.as_bytes(),
            );
            let closed = self.closed_with(None, None);
            self.settle(None, closed);
            return;
        }
        self.settle_after_panic();
        let Some(tx) = self.events.take().filter(|_| self.announced) else {
            return;
        };
        let event = self.closed_event(self.closed_with(None, None));
        // A full channel is a slow listener, which still gets the event.
        if let Err(tokio::sync::mpsc::error::TrySendError::Full(event)) = tx.try_send(event)
            && let Ok(runtime) = tokio::runtime::Handle::try_current()
        {
            runtime.spawn(async move {
                let _ = tx.send(event).await;
            });
        }
    }
}
