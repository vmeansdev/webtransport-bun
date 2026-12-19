//! Client sessions a torn-down JavaScript environment will never close.
//!
//! A connect registers its established session and queues the callback that
//! takes it. If the environment (a worker, say) is torn down in between, the
//! queued callback never runs and the handle, with its live connection, would
//! stay in the registry for the life of the process. A session JavaScript took
//! is no safer: a runtime that does not finalize the handle at teardown (Deno
//! 2.9) never drops its close signal, so the connection stays open. Each
//! environment that connects gets a cleanup hook that closes every session it
//! still holds, taken or not, and takes back their callbacks first.

use super::registry::{remove_client_registry_entry, report_client_registry_recovery};
use crate::env_teardown::EnvTeardown;
use crate::tsfn_slot::Abandon;
use once_cell::sync::Lazy;
use std::sync::{Arc, Weak};
use tokio::sync::watch;

/// What the teardown closes a session with and takes back from it.
pub(super) struct SessionTeardown {
    /// The handle's close signal, held weakly: a handle JavaScript drops
    /// still closes its session when finalized.
    pub(super) close: Weak<watch::Sender<(u32, String)>>,
    pub(super) callbacks: Vec<Arc<dyn Abandon>>,
}

/// Handle id -> the environment its connect came from, until the session ends.
static OPEN: Lazy<EnvTeardown<String, SessionTeardown>> = Lazy::new(Default::default);

/// The key this environment's connects are noted under; hooks its teardown
/// on the first connect.
pub(super) fn watch_env(env: &mut napi::Env) -> napi::Result<usize> {
    OPEN.watch(env, release_env)
}

/// An established connect's handle is in the registry, its callback queued.
pub(super) fn note_open(handle_id: &str, env_key: usize, session: SessionTeardown) {
    OPEN.note(handle_id.to_string(), env_key, session);
}

/// The session ended, or was closed by its connect's own cleanup.
pub(super) fn forget(handle_id: &str) {
    OPEN.forget(handle_id);
}

#[cfg(test)]
pub(super) fn is_noted(handle_id: &str) -> bool {
    OPEN.is_noted(handle_id)
}

/// The environment is gone: take back each session's callbacks and close it,
/// whether JavaScript took its handle or not.
pub(super) fn release_env(env_key: usize) {
    for (id, session) in OPEN.release(env_key) {
        for callback in &session.callbacks {
            callback.abandon();
        }
        let removal = remove_client_registry_entry(&id);
        if removal.poison_recovered {
            report_client_registry_recovery("environment teardown", &id);
        }
        if let Some(handle) = removal.value {
            handle.initiate_close(0, String::new());
        } else if let Some(close) = session.close.upgrade() {
            let _ = close.send((0, String::new()));
        }
    }
}
