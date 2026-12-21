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
    pub(crate) congestion: crate::client::CongestionControlMode,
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
            stream_receive_window: memory.stream_receive_window.get(),
            receive_window: memory.receive_window.get(),
            send_window: memory.send_window.get(),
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
pub(super) struct PoolEntry {
    pub(super) endpoint: wtransport::Endpoint<wtransport::endpoint::endpoint_side::Client>,
    pub(super) active_refs: AtomicU64,
    pub(super) last_used_ms: AtomicU64,
}

/// Guard that decrements pool refcount on drop.
pub struct PoolReleaseGuard {
    pub(super) entry: Arc<PoolEntry>,
    pub(super) _pool: Arc<ClientPoolManager>,
    /// Cleared when a failed connect gave the reference back itself.
    pub(super) armed: bool,
}

impl Drop for PoolReleaseGuard {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        self.entry.active_refs.fetch_sub(1, Ordering::Relaxed);
        self.entry.last_used_ms.store(now_ms(), Ordering::Relaxed);
    }
}

pub(super) fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

/// Pool limits.
pub(super) const MAX_POOL_ENTRIES: usize = 256;
pub(super) const MAX_SESSIONS_PER_KEY: u64 = 500;
pub(super) const POOL_IDLE_TIMEOUT_MS: u64 = 60_000;

/// Global pool metrics for tests.
pub(super) static POOL_HITS: AtomicU64 = AtomicU64::new(0);
pub(super) static POOL_MISSES: AtomicU64 = AtomicU64::new(0);
pub(super) static POOL_EVICT_IDLE: AtomicU64 = AtomicU64::new(0);
pub(super) static POOL_EVICT_BROKEN: AtomicU64 = AtomicU64::new(0);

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

mod manager;
pub use manager::ClientPoolManager;

#[cfg(test)]
#[path = "client_pool_tests.rs"]
mod tests;
