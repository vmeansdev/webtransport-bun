//! Servers a torn-down JavaScript environment never closed.
//!
//! A terminated worker never calls close on its server, and a runtime that
//! does not finalize the handle at teardown (Deno 2.9) would leave the server
//! accepting connections, its event batchers live, for the life of the
//! process. Each server is noted under its environment when created and
//! forgotten once its close has drained or its handle is finalized; the
//! environment's cleanup hook takes back the event callbacks of every server
//! still noted, and closes those whose close has not begun through the same
//! steps as `close()`.

use super::*;
use crate::env_teardown::EnvTeardown;
use crate::runtime_events::report_stderr;
use crate::server::wait_for_server_drain;
use crate::tsfn_slot::Abandon;
use once_cell::sync::Lazy;
use std::sync::Weak;
use std::sync::atomic::{AtomicBool, Ordering};

/// What closing a server takes, shared by its handle, the close in flight and
/// its environment's teardown.
pub(super) struct ServerCore {
    pub(super) server_id: u64,
    pub(super) metrics: Arc<ServerMetrics>,
    pub(super) session_tx: Mutex<Option<tokio::sync::mpsc::Sender<SessionEvent>>>,
    pub(super) log_tx: Mutex<Option<tokio::sync::mpsc::Sender<LogEvent>>>,
    pub(super) state: Mutex<ServerRuntimeState>,
    /// The runtime the drain runs on, taken at create: neither close nor the
    /// teardown hook reaches for the runtime statics.
    pub(super) runtime: tokio::runtime::Handle,
    /// The event callbacks, which the environment's teardown takes back.
    pub(super) callbacks: Vec<Arc<dyn Abandon>>,
    /// Set when a close begins, so the teardown never begins a second one.
    pub(super) closing: AtomicBool,
}

/// Held weakly, so a server JS drops unclosed still stops when its handle is
/// finalized.
type Unclosed = Weak<ServerCore>;

static UNCLOSED: Lazy<EnvTeardown<u64, Unclosed>> = Lazy::new(Default::default);

pub(super) fn watch_env(env: &mut Env) -> Result<usize> {
    UNCLOSED.watch(env, release_env)
}

pub(super) fn note_open(core: &Arc<ServerCore>, env_key: usize) {
    UNCLOSED.note(core.server_id, env_key, Arc::downgrade(core));
}

/// The server's close has drained or its handle was finalized: its
/// environment's teardown has nothing left to take back or close.
pub(super) fn forget(server_id: u64) {
    UNCLOSED.forget(&server_id);
}

#[cfg(test)]
pub(super) fn is_noted(server_id: u64) -> bool {
    UNCLOSED.is_noted(&server_id)
}

/// Servers whose environment may still close them. Diagnostic only.
pub(crate) fn unclosed_servers() -> usize {
    UNCLOSED.count()
}

/// The environment is gone. Runs on its JS thread during teardown, so it only
/// starts each close: the event callbacks are taken back here, a closing
/// server's too, so no runtime thread releases them while the host tears them
/// down, and the drain runs on the server's runtime within the same bounds as
/// `close()`.
pub(super) fn release_env(env_key: usize) {
    // A panic must not unwind into the host's teardown.
    let _ = panic_guard::catch_panic(|| {
        for (_, core) in UNCLOSED.release(env_key) {
            let Some(core) = core.upgrade() else {
                continue;
            };
            for callback in &core.callbacks {
                callback.abandon();
            }
            // Its own close is draining: a second would only race it.
            if core.closing.swap(true, Ordering::AcqRel) {
                continue;
            }
            let log = core.begin_close();
            let runtime = core.runtime.clone();
            runtime.spawn(async move {
                if let Some(msg) = core.drain(log, CloseDrainTiming::production()).await {
                    report_stderr!(
                        "webtransport-native: server close at environment teardown: {msg}"
                    );
                }
            });
        }
        Ok(())
    });
}

impl ServerCore {
    /// Close's first step, which never waits: stops accepting, closes every
    /// session and ends session events. Returns the log sender, kept until the
    /// drain ends so its one socket note can be heard.
    ///
    /// Locks poisoned by an earlier panic are used as they are: the flag, the
    /// shutdown sender and the event senders are each set in one step, and a
    /// server that refused to close could never be stopped.
    pub(super) fn begin_close(&self) -> Option<tokio::sync::mpsc::Sender<LogEvent>> {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(tx) = state.shutdown_tx.take() {
            let _ = tx.send(());
        }
        crate::host::engine()
            .limiter
            .cleanup_server_entries(self.server_id);
        crate::datagram_reflector::clear_owner(self.server_id);
        crate::host::sessions().close_all_for_owner(
            self.server_id,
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
        log: Option<tokio::sync::mpsc::Sender<LogEvent>>,
        timing: CloseDrainTiming,
    ) -> Option<String> {
        let close_err = wait_for_server_drain(
            crate::host::engine(),
            &self.metrics,
            self.server_id,
            timing,
            &log,
        )
        .await;
        drop(log);
        // Sessions that were still draining re-created bucket entries for this
        // server after the first cleanup; nothing can add more once drained.
        crate::host::engine()
            .limiter
            .cleanup_server_entries(self.server_id);
        close_err
    }
}
