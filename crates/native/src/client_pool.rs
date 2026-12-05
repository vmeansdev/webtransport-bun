//! Client endpoint pool for connection reuse when allowPooling=true.
//!
//! Path B (endpoint-level pooling): Pool Endpoints per compatibility key.
//! Each connect() creates a new Connection from the pooled Endpoint.

use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::client::map_connecting_error;

/// Pool compatibility key.
#[derive(Clone, Debug, Hash, Eq, PartialEq)]
pub struct PoolKey {
    pub scheme: String,
    pub host: String,
    pub port: u16,
    pub sni: Option<String>,
    pub insecure_skip_verify: bool,
    pub has_pinned_hashes: bool,
    pub ca_pem_fingerprint: Option<[u8; 32]>,
    pub require_unreliable: bool,
    pub congestion: String,
    pub shape: EndpointShape,
}

/// Everything applied once, at endpoint creation, that a later caller's
/// options could otherwise silently lose to the first caller's. Holds the
/// effective values (after defaults, clamps and the stream-cap headroom), so
/// two spellings of the same setting share an endpoint. Options applied per
/// connect (handshake timeout, per-session byte budgets, `max_datagram_size`
/// beyond its effect on the datagram buffers below) stay out of the key.
#[derive(Clone, Debug, Hash, Eq, PartialEq)]
pub struct EndpointShape {
    pub idle_timeout_ms: u64,
    /// Keep-alive actually applied: 0 when idle is unbounded or the clamped
    /// value is 0.
    pub keep_alive_ms: u64,
    pub qpack_max_table_capacity: u64,
    pub stream_receive_window: u64,
    pub receive_window: u64,
    pub send_window: u64,
    pub datagram_receive_buffer: Option<usize>,
    pub datagram_send_buffer: Option<usize>,
    /// QUIC stream caps as quinn sees them (`quinn_stream_cap`).
    pub max_bidi_streams: u64,
    pub max_uni_streams: u64,
}

impl EndpointShape {
    pub fn new(
        idle_timeout_ms: u64,
        keep_alive_interval_ms: u64,
        qpack_max_table_capacity: u64,
        limits: &crate::limits::Limits,
    ) -> Self {
        let memory = crate::transport_memory::TransportMemoryPolicy::from_limits(limits)
            .with_h1b_datagram_buffers(limits);
        Self {
            idle_timeout_ms,
            keep_alive_ms: crate::client::effective_keep_alive_ms(
                idle_timeout_ms,
                keep_alive_interval_ms,
            ),
            qpack_max_table_capacity,
            stream_receive_window: memory.stream_receive_window,
            receive_window: memory.receive_window,
            send_window: memory.send_window,
            datagram_receive_buffer: memory.datagram_receive_buffer_size,
            datagram_send_buffer: memory.datagram_send_buffer_size,
            max_bidi_streams: crate::limits::quinn_stream_cap(limits.max_streams_per_session_bidi),
            max_uni_streams: crate::limits::quinn_stream_cap(limits.max_streams_per_session_uni),
        }
    }
}

pub fn ca_pem_fingerprint(ca_pem: Option<&str>) -> Option<[u8; 32]> {
    ca_pem.map(|pem| Sha256::digest(pem.as_bytes()).into())
}

/// Shared state for a pooled endpoint.
struct PoolEntry {
    endpoint: wtransport::Endpoint<wtransport::endpoint::endpoint_side::Client>,
    active_refs: AtomicU64,
    last_used_ms: AtomicU64,
}

/// Guard that decrements pool refcount on drop.
pub struct PoolReleaseGuard {
    entry: Arc<PoolEntry>,
    _pool: Arc<ClientPoolManager>,
    _key: PoolKey,
}

impl Drop for PoolReleaseGuard {
    fn drop(&mut self) {
        self.entry.active_refs.fetch_sub(1, Ordering::Relaxed);
        self.entry.last_used_ms.store(now_ms(), Ordering::Relaxed);
    }
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

/// Pool limits.
const MAX_POOL_ENTRIES: usize = 256;
const MAX_SESSIONS_PER_KEY: u64 = 500;
const POOL_IDLE_TIMEOUT_MS: u64 = 60_000;

/// Global pool metrics for tests.
static POOL_HITS: AtomicU64 = AtomicU64::new(0);
static POOL_MISSES: AtomicU64 = AtomicU64::new(0);
static POOL_EVICT_IDLE: AtomicU64 = AtomicU64::new(0);
static POOL_EVICT_BROKEN: AtomicU64 = AtomicU64::new(0);

/// Client pool manager. Global lazy singleton.
pub struct ClientPoolManager {
    entries: Mutex<HashMap<PoolKey, Arc<PoolEntry>>>,
}

impl ClientPoolManager {
    pub fn new() -> Self {
        Self {
            entries: Mutex::new(HashMap::new()),
        }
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
            Box<dyn std::error::Error + Send + Sync>,
        >,
    ) -> std::result::Result<
        (
            wtransport::Connection,
            PoolReleaseGuard,
            bool, /* was_pool_hit */
        ),
        Box<dyn std::error::Error + Send + Sync>,
    > {
        let (entry, was_hit) = {
            let mut guard = self.entries.lock().map_err(|_| "pool lock poisoned")?;
            self.evict_idle_under_lock(&mut guard);
            // Only a brand-new key needs headroom. If the pool is full and no
            // idle entry can be evicted, reject rather than growing past the cap.
            if !guard.contains_key(&key)
                && guard.len() >= MAX_POOL_ENTRIES
                && !self.evict_one_under_lock(&mut guard)
            {
                return Err("E_LIMIT_EXCEEDED: connection pool full".into());
            }
            match guard.get(&key) {
                Some(ent) => {
                    // Reserve a ref atomically under the pool lock: a plain
                    // load-check then increment-after-unlock let N concurrent
                    // acquirers each pass the cap and overshoot it by N-1.
                    if ent
                        .active_refs
                        .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |r| {
                            (r < MAX_SESSIONS_PER_KEY).then_some(r + 1)
                        })
                        .is_err()
                    {
                        return Err("E_LIMIT_EXCEEDED: max sessions per pool key".into());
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

        if was_hit {
            POOL_HITS.fetch_add(1, Ordering::Relaxed);
        } else {
            POOL_MISSES.fetch_add(1, Ordering::Relaxed);
        }
        let connect_result = tokio::time::timeout(
            tokio::time::Duration::from_millis(handshake_timeout_ms),
            entry.endpoint.connect(connect_url),
        )
        .await;

        let conn = match connect_result {
            Ok(Ok(conn)) => conn,
            Ok(Err(err)) => {
                self.release_failed_entry(&key, &entry);
                return Err(map_connecting_error(err));
            }
            Err(_elapsed) => {
                self.release_failed_entry(&key, &entry);
                return Err("E_HANDSHAKE_TIMEOUT".into());
            }
        };

        let release_guard = PoolReleaseGuard {
            entry: Arc::clone(&entry),
            _pool: Arc::clone(self),
            _key: key.clone(),
        };

        Ok((conn, release_guard, was_hit))
    }

    fn release_failed_entry(&self, key: &PoolKey, entry: &Arc<PoolEntry>) {
        entry.active_refs.fetch_sub(1, Ordering::Relaxed);
        entry.last_used_ms.store(now_ms(), Ordering::Relaxed);

        let mut guard = match self.entries.lock() {
            Ok(guard) => guard,
            Err(_) => return,
        };
        let should_remove = guard
            .get(key)
            .map(|current| Arc::ptr_eq(current, entry))
            .unwrap_or(false);
        if should_remove {
            guard.remove(key);
            POOL_EVICT_BROKEN.fetch_add(1, Ordering::Relaxed);
        }
    }

    fn evict_idle_under_lock(&self, guard: &mut HashMap<PoolKey, Arc<PoolEntry>>) {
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
            POOL_EVICT_IDLE.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// Evict the least-recently-used idle entry. Returns whether an entry was
    /// evicted (false means every entry is busy, so the pool cannot shrink).
    fn evict_one_under_lock(&self, guard: &mut HashMap<PoolKey, Arc<PoolEntry>>) -> bool {
        let victim = guard
            .iter()
            .filter(|(_, ent)| ent.active_refs.load(Ordering::Relaxed) == 0)
            .min_by_key(|(_, ent)| ent.last_used_ms.load(Ordering::Relaxed))
            .map(|(k, _)| k.clone());
        if let Some(k) = victim {
            guard.remove(&k);
            POOL_EVICT_IDLE.fetch_add(1, Ordering::Relaxed);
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

/// Pool metrics snapshot for tests and observability.
#[derive(Default)]
pub struct PoolMetricsSnapshot {
    pub hits: u64,
    pub misses: u64,
    pub evict_idle: u64,
    pub evict_broken: u64,
}

pub fn pool_metrics_snapshot() -> PoolMetricsSnapshot {
    PoolMetricsSnapshot {
        hits: POOL_HITS.load(Ordering::Relaxed),
        misses: POOL_MISSES.load(Ordering::Relaxed),
        evict_idle: POOL_EVICT_IDLE.load(Ordering::Relaxed),
        evict_broken: POOL_EVICT_BROKEN.load(Ordering::Relaxed),
    }
}

#[cfg(test)]
mod tests {
    use super::{ca_pem_fingerprint, EndpointShape, PoolKey};
    use crate::limits::Limits;
    use std::collections::hash_map::DefaultHasher;
    use std::hash::{Hash, Hasher};

    fn shape(idle: u64, keep_alive: u64, qpack: u64, limits: &Limits) -> EndpointShape {
        EndpointShape::new(idle, keep_alive, qpack, limits)
    }

    fn default_shape() -> EndpointShape {
        shape(30_000, 10_000, 0, &Limits::default())
    }

    fn key_with(
        ca_pem: Option<&str>,
        pinned: bool,
        insecure: bool,
        shape: EndpointShape,
    ) -> PoolKey {
        PoolKey {
            scheme: "https".to_string(),
            host: "example.test".to_string(),
            port: 443,
            sni: Some("example.test".to_string()),
            insecure_skip_verify: insecure,
            has_pinned_hashes: pinned,
            ca_pem_fingerprint: ca_pem_fingerprint(ca_pem),
            require_unreliable: false,
            congestion: "default".to_string(),
            shape,
        }
    }

    fn key(ca_pem: Option<&str>, pinned: bool, insecure: bool) -> PoolKey {
        key_with(ca_pem, pinned, insecure, default_shape())
    }

    fn hash_of(key: &PoolKey) -> u64 {
        let mut hasher = DefaultHasher::new();
        key.hash(&mut hasher);
        hasher.finish()
    }

    #[test]
    fn pool_key_keeps_trust_domains_separate() {
        assert_eq!(
            key(Some("ca-a"), false, false),
            key(Some("ca-a"), false, false)
        );
        assert_ne!(
            key(Some("ca-a"), false, false),
            key(Some("ca-b"), false, false)
        );
        assert_ne!(key(None, false, false), key(Some("ca-a"), false, false));
        assert_ne!(key(None, false, false), key(None, true, false));
        assert_ne!(key(None, false, false), key(None, false, true));
    }

    #[test]
    fn pool_key_separates_every_endpoint_shaping_option() {
        let base = key(None, false, false);
        let d = Limits::default();
        let variants: Vec<(&str, EndpointShape)> = vec![
            ("idle timeout", shape(45_000, 10_000, 0, &d)),
            ("keep-alive", shape(30_000, 5_000, 0, &d)),
            ("qpack capacity", shape(30_000, 10_000, 4096, &d)),
            (
                "stream receive window",
                shape(
                    30_000,
                    10_000,
                    0,
                    &Limits {
                        stream_receive_window: Some(64 * 1024),
                        ..d.clone()
                    },
                ),
            ),
            (
                "receive window",
                shape(
                    30_000,
                    10_000,
                    0,
                    &Limits {
                        receive_window: Some(8 << 20),
                        ..d.clone()
                    },
                ),
            ),
            (
                "send window",
                shape(
                    30_000,
                    10_000,
                    0,
                    &Limits {
                        send_window: Some(8 << 20),
                        ..d.clone()
                    },
                ),
            ),
            (
                "bidi stream cap",
                shape(
                    30_000,
                    10_000,
                    0,
                    &Limits {
                        max_streams_per_session_bidi: 7,
                        ..d.clone()
                    },
                ),
            ),
            (
                "uni stream cap",
                shape(
                    30_000,
                    10_000,
                    0,
                    &Limits {
                        max_streams_per_session_uni: 7,
                        ..d.clone()
                    },
                ),
            ),
        ];
        for (label, other) in variants {
            let other_key = key_with(None, false, false, other);
            assert_ne!(base, other_key, "{label} must separate pooled endpoints");
        }
    }

    #[test]
    fn pool_key_shares_equivalent_effective_settings() {
        let d = Limits::default();
        // Explicitly passing the default for a window equals leaving it unset.
        let explicit = Limits {
            stream_receive_window: Some(d.max_queued_bytes_per_stream),
            receive_window: Some(d.max_queued_bytes_per_session),
            send_window: Some(d.max_queued_bytes_per_session),
            ..d.clone()
        };
        let a = key_with(None, false, false, shape(30_000, 10_000, 0, &d));
        let b = key_with(None, false, false, shape(30_000, 10_000, 0, &explicit));
        assert_eq!(a, b);
        assert_eq!(hash_of(&a), hash_of(&b));

        // Stream caps that quinn clamps to the same value share an endpoint.
        let over = Limits {
            max_streams_per_session_bidi: 70_000,
            ..d.clone()
        };
        let way_over = Limits {
            max_streams_per_session_bidi: u64::MAX,
            ..d.clone()
        };
        assert_eq!(
            key_with(None, false, false, shape(30_000, 10_000, 0, &over)),
            key_with(None, false, false, shape(30_000, 10_000, 0, &way_over)),
        );

        // Keep-alive is clamped to idle/2 and ignored entirely without an idle
        // timeout, so those spellings are the same endpoint.
        assert_eq!(
            key_with(None, false, false, shape(30_000, 15_000, 0, &d)),
            key_with(None, false, false, shape(30_000, 90_000, 0, &d)),
        );
        assert_eq!(
            key_with(None, false, false, shape(0, 5_000, 0, &d)),
            key_with(None, false, false, shape(0, 0, 0, &d)),
        );
    }
}
