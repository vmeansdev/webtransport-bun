//! Pooled QUIC client endpoint manager and idle eviction.

use super::*;
use crate::error::{WtCode, WtError};
use std::sync::MutexGuard;

/// The endpoints one engine's pooled connects share.
pub struct ClientPoolManager {
    pub(super) entries: Mutex<HashMap<PoolKey, Arc<PoolEntry>>>,
    counters: PoolCounters,
}

impl ClientPoolManager {
    pub fn new() -> Self {
        Self {
            entries: Mutex::new(HashMap::new()),
            counters: PoolCounters::default(),
        }
    }

    pub fn metrics(&self) -> PoolMetricsSnapshot {
        PoolMetricsSnapshot {
            hits: self.counters.hits.load(Ordering::Relaxed),
            misses: self.counters.misses.load(Ordering::Relaxed),
            evict_idle: self.counters.evict_idle.load(Ordering::Relaxed),
            evict_broken: self.counters.evict_broken.load(Ordering::Relaxed),
        }
    }

    /// A poisoned lock is used as it is: entries are inserted and removed
    /// whole, and refusing would fail every pooled connect from then on.
    fn entries(&self) -> MutexGuard<'_, HashMap<PoolKey, Arc<PoolEntry>>> {
        self.entries.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Acquire a connection from the pool, or create a new endpoint and connect.
    /// Returns (Connection, PoolReleaseGuard) when pooling; guard must be held until session closes.
    pub async fn acquire_connect(
        self: &Arc<Self>,
        key: PoolKey,
        connect_url: &str,
        handshake_timeout_ms: u64,
        create_endpoint: impl FnOnce() -> std::result::Result<
            wtransport::Endpoint<wtransport::endpoint::endpoint_side::Client>,
            WtError,
        >,
    ) -> std::result::Result<
        (
            wtransport::Connection,
            PoolReleaseGuard,
            bool, /* was_pool_hit */
        ),
        WtError,
    > {
        let (entry, was_hit) = {
            let mut guard = self.entries();
            self.evict_idle_under_lock(&mut guard);
            // Only a brand-new key needs headroom. If the pool is full and no
            // idle entry can be evicted, reject rather than growing past the cap.
            if !guard.contains_key(&key)
                && guard.len() >= MAX_POOL_ENTRIES
                && !self.evict_one_under_lock(&mut guard)
            {
                return Err(WtError::new(
                    WtCode::ELimitExceeded,
                    "connection pool full".to_string(),
                ));
            }
            match guard.get(&key) {
                Some(ent) => {
                    // Reserve a ref atomically under the pool lock: a plain
                    // load-check then increment-after-unlock let N concurrent
                    // acquirers each pass the cap and overshoot it by N-1.
                    if ent
                        .active_refs
                        .try_update(Ordering::SeqCst, Ordering::SeqCst, |r| {
                            (r < MAX_SESSIONS_PER_KEY).then_some(r + 1)
                        })
                        .is_err()
                    {
                        return Err(WtError::new(
                            WtCode::ELimitExceeded,
                            "max sessions per pool key".to_string(),
                        ));
                    }
                    (Arc::clone(ent), true)
                }
                None => {
                    let endpoint = create_endpoint()?;
                    let ent = Arc::new(PoolEntry {
                        // Starts at 1: this caller's reserved ref (no external
                        // increment below, so the cap is never overshot).
                        endpoint,
                        active_refs: AtomicU64::new(1),
                        last_used_ms: AtomicU64::new(now_ms()),
                    });
                    guard.insert(key.clone(), Arc::clone(&ent));
                    (ent, false)
                }
            }
        };

        // Holds the reference taken above from here on, so a connect that is
        // dropped or panics gives it back too.
        let mut release_guard = PoolReleaseGuard {
            entry: Arc::clone(&entry),
            _pool: Arc::clone(self),
            armed: true,
        };

        if was_hit {
            self.counters.hits.fetch_add(1, Ordering::Relaxed);
        } else {
            self.counters.misses.fetch_add(1, Ordering::Relaxed);
        }
        let connect_result = tokio::time::timeout(
            tokio::time::Duration::from_millis(handshake_timeout_ms),
            entry.endpoint.connect(connect_url),
        )
        .await;

        let conn = match connect_result {
            Ok(Ok(conn)) => conn,
            Ok(Err(err)) => {
                release_guard.armed = false;
                self.release_failed_entry(&key, &entry);
                return Err(map_connecting_error(err));
            }
            Err(_elapsed) => {
                release_guard.armed = false;
                self.release_failed_entry(&key, &entry);
                return Err(WtError::bare(WtCode::EHandshakeTimeout));
            }
        };

        Ok((conn, release_guard, was_hit))
    }

    pub(super) fn release_failed_entry(&self, key: &PoolKey, entry: &Arc<PoolEntry>) {
        entry.active_refs.fetch_sub(1, Ordering::Relaxed);
        entry.last_used_ms.store(now_ms(), Ordering::Relaxed);

        let mut guard = self.entries();
        let should_remove = guard
            .get(key)
            .map(|current| Arc::ptr_eq(current, entry))
            .unwrap_or(false);
        if should_remove {
            guard.remove(key);
            self.counters.evict_broken.fetch_add(1, Ordering::Relaxed);
        }
    }

    pub(super) fn evict_idle_under_lock(&self, guard: &mut HashMap<PoolKey, Arc<PoolEntry>>) {
        let now = now_ms();
        let to_remove: Vec<PoolKey> = guard
            .iter()
            .filter(|(_, ent)| {
                ent.active_refs.load(Ordering::Relaxed) == 0
                    && now.saturating_sub(ent.last_used_ms.load(Ordering::Relaxed))
                        > POOL_IDLE_TIMEOUT_MS
            })
            .map(|(k, _)| k.clone())
            .collect();
        for k in to_remove {
            guard.remove(&k);
            self.counters.evict_idle.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// Evict the least-recently-used idle entry. Returns whether an entry was
    /// evicted (false means every entry is busy, so the pool cannot shrink).
    pub(super) fn evict_one_under_lock(
        &self,
        guard: &mut HashMap<PoolKey, Arc<PoolEntry>>,
    ) -> bool {
        let victim = guard
            .iter()
            .filter(|(_, ent)| ent.active_refs.load(Ordering::Relaxed) == 0)
            .min_by_key(|(_, ent)| ent.last_used_ms.load(Ordering::Relaxed))
            .map(|(k, _)| k.clone());
        if let Some(k) = victim {
            guard.remove(&k);
            self.counters.evict_idle.fetch_add(1, Ordering::Relaxed);
            true
        } else {
            false
        }
    }
}

impl Default for ClientPoolManager {
    fn default() -> Self {
        Self::new()
    }
}
