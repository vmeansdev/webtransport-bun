//! What a torn-down JavaScript environment leaves behind.
//!
//! A worker that is terminated never calls close on what it opened, and not
//! every runtime finalizes the objects that hold it (Deno 2.9 does not). Each
//! owner notes what it holds under its environment, and that environment's
//! cleanup hook, installed once per environment, releases every entry still
//! noted. An entry is forgotten when its owner lets it go another way, so the
//! hook never releases it twice and entries do not pile up.

use std::borrow::Borrow;
use std::collections::{HashMap, HashSet};
use std::hash::Hash;
use std::sync::{Mutex, MutexGuard};

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Entries of one kind, keyed by id, each under the environment it came from.
pub(crate) struct EnvTeardown<K, V> {
    /// Environments that already have this kind's cleanup hook.
    hooked: Mutex<HashSet<usize>>,
    noted: Mutex<HashMap<K, (usize, V)>>,
}

impl<K: Eq + Hash, V> Default for EnvTeardown<K, V> {
    fn default() -> Self {
        Self {
            hooked: Mutex::default(),
            noted: Mutex::default(),
        }
    }
}

impl<K: Eq + Hash, V> EnvTeardown<K, V> {
    /// The key this environment's entries are noted under; installs `release`
    /// as its cleanup hook the first time.
    pub(crate) fn watch(&self, env: &mut napi::Env, release: fn(usize)) -> napi::Result<usize> {
        let key = env.raw() as usize;
        register_once(&self.hooked, key, |key| {
            env.add_env_cleanup_hook(key, release)
        })
    }

    pub(crate) fn note(&self, id: K, env_key: usize, value: V) {
        lock(&self.noted).insert(id, (env_key, value));
    }

    /// The entry left another way: the hook must not release it.
    pub(crate) fn forget<Q>(&self, id: &Q) -> Option<V>
    where
        K: Borrow<Q>,
        Q: Eq + Hash + ?Sized,
    {
        lock(&self.noted).remove(id).map(|(_, value)| value)
    }

    /// The environment is gone: takes every entry it still holds. Its key
    /// may be reused by a later environment, which then gets a hook of its own.
    pub(crate) fn release(&self, env_key: usize) -> Vec<(K, V)> {
        lock(&self.hooked).remove(&env_key);
        lock(&self.noted)
            .extract_if(|_, (key, _)| *key == env_key)
            .map(|(id, (_, value))| (id, value))
            .collect()
    }

    pub(crate) fn count(&self) -> usize {
        lock(&self.noted).len()
    }

    #[cfg(test)]
    pub(crate) fn is_noted<Q>(&self, id: &Q) -> bool
    where
        K: Borrow<Q>,
        Q: Eq + Hash + ?Sized,
    {
        lock(&self.noted).contains_key(id)
    }
}

// Reserve the key before registration and make a failed registration retryable.
// Never hold the registry lock across the host callback.
pub(crate) fn register_once<T, E>(
    hooked: &Mutex<HashSet<usize>>,
    key: usize,
    install: impl FnOnce(usize) -> Result<T, E>,
) -> Result<usize, E> {
    if lock(hooked).insert(key)
        && let Err(err) = install(key)
    {
        lock(hooked).remove(&key);
        return Err(err);
    }
    Ok(key)
}

#[cfg(test)]
#[path = "env_teardown_tests.rs"]
mod tests;
