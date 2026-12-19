//! Connects whose handle a torn-down JavaScript environment will never take.
//!
//! A connect registers its established session and queues the callback that
//! takes it. If the environment (a worker, say) is torn down in between, the
//! queued callback never runs and the handle, with its live connection, would
//! stay in the registry for the life of the process. Each environment that
//! connects gets a cleanup hook that closes what it never took.

use super::registry::{remove_client_registry_entry, report_client_registry_recovery};
use crate::env_teardown::EnvTeardown;
use once_cell::sync::Lazy;

/// Handle id -> the environment its connect came from, until taken.
static UNTAKEN: Lazy<EnvTeardown<String, ()>> = Lazy::new(Default::default);

/// The key this environment's connects are noted under; hooks its teardown
/// on the first connect.
pub(super) fn watch_env(env: &mut napi::Env) -> napi::Result<usize> {
    UNTAKEN.watch(env, release_env)
}

/// An established connect's handle is in the registry, its callback queued.
pub(super) fn note_untaken(handle_id: &str, env_key: usize) {
    UNTAKEN.note(handle_id.to_string(), env_key, ());
}

/// The handle left the registry another way: taken, or cleaned up.
pub(super) fn note_taken(handle_id: &str) {
    UNTAKEN.forget(handle_id);
}

/// The environment is gone: close every handle it never took.
pub(super) fn release_env(env_key: usize) {
    for (id, ()) in UNTAKEN.release(env_key) {
        let removal = remove_client_registry_entry(&id);
        if removal.poison_recovered {
            report_client_registry_recovery("environment teardown", &id);
        }
        if let Some(handle) = removal.value {
            handle.initiate_close(0, String::new());
        }
    }
}
