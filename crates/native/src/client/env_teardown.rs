//! Connects whose handle a torn-down JavaScript environment will never take.
//!
//! A connect registers its established session and queues the callback that
//! takes it. If the environment (a worker, say) is torn down in between, the
//! queued callback never runs and the handle, with its live connection, would
//! stay in the registry for the life of the process. Each environment that
//! connects gets a cleanup hook that closes what it never took.

use super::registry::{remove_client_registry_entry, report_client_registry_recovery};
use once_cell::sync::Lazy;
use std::collections::{HashMap, HashSet};
use std::sync::{Mutex, MutexGuard};

/// Handle id -> the environment its connect came from, until taken.
static UNTAKEN: Lazy<Mutex<HashMap<String, usize>>> = Lazy::new(Default::default);
/// Environments that already have the cleanup hook.
static HOOKED: Lazy<Mutex<HashSet<usize>>> = Lazy::new(Default::default);

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// The key this environment's connects are noted under; hooks its teardown
/// on the first connect.
pub(super) fn watch_env(env: &mut napi::Env) -> napi::Result<usize> {
    let key = env.raw() as usize;
    register_once(&HOOKED, key, |key| {
        env.add_env_cleanup_hook(key, release_env)
    })
}

// Reserve the key before registration and make a failed registration retryable.
// Never hold the registry lock across the host callback.
pub(super) fn register_once<T, E>(
    hooked: &Mutex<HashSet<usize>>,
    key: usize,
    install: impl FnOnce(usize) -> Result<T, E>,
) -> Result<usize, E> {
    if lock(hooked).insert(key) {
        if let Err(err) = install(key) {
            lock(hooked).remove(&key);
            return Err(err);
        }
    }
    Ok(key)
}

/// An established connect's handle is in the registry, its callback queued.
pub(super) fn note_untaken(handle_id: &str, env_key: usize) {
    lock(&UNTAKEN).insert(handle_id.to_string(), env_key);
}

/// The handle left the registry another way: taken, or cleaned up.
pub(super) fn note_taken(handle_id: &str) {
    lock(&UNTAKEN).remove(handle_id);
}

/// The environment is gone: close every handle it never took.
pub(super) fn release_env(env_key: usize) {
    lock(&HOOKED).remove(&env_key);
    let ids: Vec<String> = {
        let mut untaken = lock(&UNTAKEN);
        let ids: Vec<String> = untaken
            .iter()
            .filter(|(_, key)| **key == env_key)
            .map(|(id, _)| id.clone())
            .collect();
        for id in &ids {
            untaken.remove(id);
        }
        ids
    };
    for id in ids {
        let removal = remove_client_registry_entry(&id);
        if removal.poison_recovered {
            report_client_registry_recovery("environment teardown", &id);
        }
        if let Some(handle) = removal.value {
            handle.initiate_close(0, String::new());
        }
    }
}
