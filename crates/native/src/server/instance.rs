//! A running server, as its owner holds it.

use super::*;
use crate::engine::EngineRef;
use crate::{LogEvent, SessionEvent};
use std::sync::Mutex;
use std::sync::atomic::AtomicBool;
use tokio::sync::mpsc;

/// Dropping it stops the server from accepting; [`Self::begin_close`] and
/// [`Self::drain`] close it in order. Its engine closes it at shutdown.
pub(crate) struct Server {
    pub(crate) engine: EngineRef,
    pub(crate) id: u64,
    pub(crate) metrics: Arc<ServerMetrics>,
    pub(crate) session_tx: Mutex<Option<mpsc::Sender<SessionEvent>>>,
    pub(crate) log_tx: Mutex<Option<mpsc::Sender<LogEvent>>>,
    pub(crate) state: Mutex<ServerRuntimeState>,
    /// Set by whoever begins the close, so nobody begins a second one.
    pub(crate) closing: AtomicBool,
}

impl Server {
    pub(crate) fn new(
        engine: &EngineRef,
        id: u64,
        metrics: Arc<ServerMetrics>,
        session_tx: Option<mpsc::Sender<SessionEvent>>,
        log_tx: Option<mpsc::Sender<LogEvent>>,
        state: ServerRuntimeState,
    ) -> Arc<Self> {
        let server = Arc::new(Self {
            engine: Arc::clone(engine),
            id,
            metrics,
            session_tx: Mutex::new(session_tx),
            log_tx: Mutex::new(log_tx),
            state: Mutex::new(state),
            closing: AtomicBool::new(false),
        });
        engine.open.note_server(&server);
        server
    }

    /// Close's first step, which never waits: stops accepting, closes every
    /// session and ends session events. Returns the log sender, kept until the
    /// drain ends so its one socket note can be heard.
    ///
    /// Locks poisoned by an earlier panic are used as they are: the flag, the
    /// shutdown sender and the event senders are each set in one step, and a
    /// server that refused to close could never be stopped.
    pub(crate) fn begin_close(&self) -> Option<mpsc::Sender<LogEvent>> {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(tx) = state.shutdown_tx.take() {
            let _ = tx.send(());
        }
        self.engine.limiter.cleanup_server_entries(self.id);
        crate::datagram_reflector::clear_owner(self.id);
        self.engine.sessions.close_all_for_owner(
            self.id,
            crate::SERVER_CLOSING_CLOSE_CODE,
            crate::SERVER_CLOSING_CLOSE_REASON.as_bytes(),
        );
        self.session_tx
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        self.log_tx.lock().unwrap_or_else(|e| e.into_inner()).take()
    }

    /// Waits for the server's tasks, sessions and promises to end, aborting
    /// them past the grace period; the log channel closes before it returns.
    pub(crate) async fn drain(
        &self,
        log: Option<mpsc::Sender<LogEvent>>,
        timing: CloseDrainTiming,
    ) -> Option<String> {
        let close_err =
            wait_for_server_drain(&self.engine, &self.metrics, self.id, timing, &log).await;
        drop(log);
        // Sessions that were still draining re-created bucket entries for this
        // server after the first cleanup; nothing can add more once drained.
        self.engine.limiter.cleanup_server_entries(self.id);
        close_err
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.engine.open.forget_server(self.id);
    }
}
