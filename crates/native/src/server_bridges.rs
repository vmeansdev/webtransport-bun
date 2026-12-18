//! Server stream bridges: aborted at the close abort phase, never counted by
//! the drain predicate (see `server_runtime_is_idle`).

use dashmap::DashMap;
use once_cell::sync::Lazy;
use std::sync::atomic::{AtomicU64, Ordering};
use tokio::task::AbortHandle;

enum Slot {
    /// Registered before its task exists, so no abort can miss it.
    Starting {
        abort: bool,
    },
    Live(AbortHandle),
}

static NEXT_BRIDGE: AtomicU64 = AtomicU64::new(1);
static BRIDGES: Lazy<DashMap<(u64, u64), Slot>> = Lazy::new(DashMap::new);

pub(crate) fn release_empty_shards() {
    crate::native_memory::release_empty_shards(&BRIDGES);
}

/// Owned by the bridge future, so it drops however the bridge ends: finished,
/// panicked, aborted, or aborted before its first poll. Its slot exists from
/// before the task was spawned until this drop removes it.
struct Registered((u64, u64));

impl Drop for Registered {
    fn drop(&mut self) {
        BRIDGES.remove(&self.0);
    }
}

/// A slot taken before the bridge's task is spawned.
struct Reservation((u64, u64));

impl Reservation {
    fn new(owner: u64) -> Self {
        let key = (owner, NEXT_BRIDGE.fetch_add(1, Ordering::Relaxed));
        BRIDGES.insert(key, Slot::Starting { abort: false });
        Self(key)
    }

    fn start<F>(self, rt: &tokio::runtime::Runtime, bridge: F)
    where
        F: std::future::Future<Output = ()> + Send + 'static,
    {
        let registered = Registered(self.0);
        let handle = rt.spawn(async move {
            let _registered = registered;
            bridge.await;
        });
        // No entry: the bridge already ended and removed it.
        let requested = BRIDGES.get_mut(&self.0).is_some_and(|mut slot| {
            let requested = matches!(*slot, Slot::Starting { abort: true });
            *slot = Slot::Live(handle.abort_handle());
            requested
        });
        // Outside the shard lock, which the bridge's own drop takes.
        if requested {
            handle.abort();
        }
    }
}

/// Spawn one server stream bridge on `rt`, abortable by `abort_owner(owner)`.
pub(crate) fn spawn<F>(rt: &tokio::runtime::Runtime, owner: u64, bridge: F)
where
    F: std::future::Future<Output = ()> + Send + 'static,
{
    Reservation::new(owner).start(rt, bridge);
}

/// Abort every bridge of `owner`, including one whose spawner has not yet
/// stored its handle: that spawner aborts it. Each one leaves the registry
/// when its future drops; its own drop guard resets or stops its stream.
pub(crate) fn abort_owner(owner: u64) -> usize {
    let mut starting = 0;
    let mut live = Vec::new();
    for mut entry in BRIDGES.iter_mut() {
        if entry.key().0 != owner {
            continue;
        }
        match entry.value_mut() {
            Slot::Starting { abort } => {
                *abort = true;
                starting += 1;
            }
            Slot::Live(handle) => live.push(handle.clone()),
        }
    }
    // Outside the shard locks, which each bridge's own drop takes.
    for handle in &live {
        handle.abort();
    }
    starting + live.len()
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
