//! A running server, as its owner holds it.

use super::*;
use crate::datagram_mirror::MirrorOutcome;
use crate::engine::EngineRef;
use crate::session::{send_datagram_mirror_for_owner, send_datagram_mirror_paced_for_owner};
use crate::{LogEvent, SessionEvent};
use std::sync::Mutex;
use tokio::sync::mpsc;

/// Dropping it stops the server from accepting; [`Self::close`] ends it in
/// order. Its engine closes it at shutdown.
pub struct Server {
    pub(crate) engine: EngineRef,
    pub id: u64,
    pub metrics: Arc<ServerMetrics>,
    pub session_tx: Mutex<Option<mpsc::Sender<SessionEvent>>>,
    pub log_tx: Mutex<Option<mpsc::Sender<LogEvent>>>,
    pub state: Mutex<ServerRuntimeState>,
    pub(super) close: super::close::ServerClose,
    /// The runtime it was started on, which its drain runs on too.
    pub(super) runtime: tokio::runtime::Handle,
}

impl Server {
    pub fn new(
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
            close: Default::default(),
            runtime: engine.server_runtime().clone(),
        });
        engine.open.note_server(&server);
        server
    }

    pub fn runtime(&self) -> &tokio::runtime::Handle {
        &self.runtime
    }

    /// Sends one datagram to many sessions of this server, by id, without
    /// waiting for any of them.
    pub fn mirror_datagram<T: AsRef<str>>(&self, targets: &[T], payload: &[u8]) -> MirrorOutcome {
        let sessions = &self.engine.sessions;
        send_datagram_mirror_for_owner(sessions, self.id, targets, payload, &self.metrics)
    }

    /// [`Self::mirror_datagram`] on the egress pacer's schedule: what was
    /// admitted to it, not what was sent. `None` without a pacer.
    pub fn mirror_datagram_paced(
        &self,
        targets: Vec<String>,
        payload: Vec<u8>,
    ) -> Option<MirrorOutcome> {
        let metrics = &self.metrics;
        send_datagram_mirror_paced_for_owner(&self.engine, self.id, targets, payload, metrics)
    }

    pub fn metrics_snapshot(&self) -> WtResult<crate::metrics::ServerMetricsSnapshot> {
        let tls = self.state()?.tls_resolver.metrics_snapshot();
        Ok(self.metrics.snapshot_for_owner(&self.engine, self.id, tls))
    }

    /// Changes the certificates of the handshakes that follow, all of it or
    /// nothing. Parses them under the state lock.
    pub fn update_tls(&self, update: crate::server_tls::TlsUpdate) -> WtResult<()> {
        rotate_tls_config(&mut *self.state()?, update)
    }

    fn state(&self) -> WtResult<std::sync::MutexGuard<'_, ServerRuntimeState>> {
        self.state
            .lock()
            .map_err(|_| WtError::exact("E_INTERNAL: server state lock poisoned"))
    }

    /// Close's first step, which never waits: stops accepting, closes every
    /// session and ends session events. Returns the log sender, kept until the
    /// drain ends so its one socket note can be heard.
    ///
    /// Locks poisoned by an earlier panic are used as they are: the flag, the
    /// shutdown sender and the event senders are each set in one step, and a
    /// server that refused to close could never be stopped.
    pub(super) fn begin_close(&self) -> Option<mpsc::Sender<LogEvent>> {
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
    pub(super) async fn drain(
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
