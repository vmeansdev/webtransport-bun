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
use crate::server::Server;
use crate::tsfn_slot::Abandon;
use once_cell::sync::Lazy;
use std::sync::Weak;
use std::sync::atomic::Ordering;

/// A server and what its environment's teardown takes back, shared by its
/// handle, the close in flight and that teardown.
pub(super) struct ServerCore {
    pub(super) server: Arc<Server>,
    /// The runtime the drain runs on, taken at create: neither close nor the
    /// teardown hook starts one.
    pub(super) runtime: tokio::runtime::Handle,
    pub(super) callbacks: Vec<Arc<dyn Abandon>>,
}

/// Held weakly, so a server JS drops unclosed still stops when its handle is
/// finalized.
type Unclosed = Weak<ServerCore>;

static UNCLOSED: Lazy<EnvTeardown<u64, Unclosed>> = Lazy::new(Default::default);

pub(super) fn watch_env(env: &mut Env) -> Result<usize> {
    UNCLOSED.watch(env, release_env)
}

pub(super) fn note_open(core: &Arc<ServerCore>, env_key: usize) {
    UNCLOSED.note(core.server.id, env_key, Arc::downgrade(core));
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
            if core.server.closing.swap(true, Ordering::AcqRel) {
                continue;
            }
            let log = core.server.begin_close();
            let runtime = core.runtime.clone();
            runtime.spawn(async move {
                if let Some(msg) = core.server.drain(log, CloseDrainTiming::production()).await {
                    crate::process::report!(
                        "webtransport-native: server close at environment teardown: {msg}"
                    );
                }
            });
        }
        Ok(())
    });
}
