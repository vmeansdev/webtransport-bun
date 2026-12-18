//! Server stream bridges: aborted at the close abort phase, never counted by
//! the drain predicate (see `server_runtime_is_idle`).

use dashmap::mapref::entry::Entry;
use dashmap::DashMap;
use once_cell::sync::Lazy;
use std::sync::atomic::{AtomicU64, Ordering};
use tokio::task::AbortHandle;

enum Slot {
    Live(AbortHandle),
    /// The bridge ended before its spawner registered it.
    Ended,
}

static NEXT_BRIDGE: AtomicU64 = AtomicU64::new(1);
static BRIDGES: Lazy<DashMap<(u64, u64), Slot>> = Lazy::new(DashMap::new);

pub(crate) fn release_empty_shards() {
    crate::native_memory::release_empty_shards(&BRIDGES);
}

/// Owned by the bridge future, so it drops however the bridge ends: finished,
/// panicked, aborted, or aborted before its first poll.
struct Registered((u64, u64));

impl Drop for Registered {
    fn drop(&mut self) {
        match BRIDGES.entry(self.0) {
            Entry::Occupied(entry) => {
                entry.remove();
            }
            Entry::Vacant(entry) => {
                entry.insert(Slot::Ended);
            }
        }
    }
}

/// Spawn one server stream bridge on `rt`, abortable by `abort_owner(owner)`.
pub(crate) fn spawn<F>(rt: &tokio::runtime::Runtime, owner: u64, bridge: F)
where
    F: std::future::Future<Output = ()> + Send + 'static,
{
    let key = (owner, NEXT_BRIDGE.fetch_add(1, Ordering::Relaxed));
    let registered = Registered(key);
    let handle = rt.spawn(async move {
        let _registered = registered;
        bridge.await;
    });
    match BRIDGES.entry(key) {
        Entry::Occupied(ended) => {
            ended.remove();
        }
        Entry::Vacant(entry) => {
            entry.insert(Slot::Live(handle.abort_handle()));
        }
    }
}

/// Abort every live bridge of `owner`. Each one leaves the registry when its
/// future drops; its own drop guard resets or stops its stream.
pub(crate) fn abort_owner(owner: u64) -> usize {
    let live: Vec<AbortHandle> = BRIDGES
        .iter()
        .filter(|entry| entry.key().0 == owner)
        .filter_map(|entry| match entry.value() {
            Slot::Live(handle) => Some(handle.clone()),
            Slot::Ended => None,
        })
        .collect();
    for handle in &live {
        handle.abort();
    }
    live.len()
}

#[cfg(test)]
pub(crate) fn registered_for(owner: u64) -> usize {
    BRIDGES
        .iter()
        .filter(|entry| entry.key().0 == owner)
        .count()
}

#[cfg(test)]
#[path = "server_bridges_tests.rs"]
mod tests;
