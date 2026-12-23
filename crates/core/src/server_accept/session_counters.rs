//! Per-session lifecycle counters, taken at admission and released exactly once.

use crate::engine::EngineRef;
use crate::runtime_events::{SESSION_ID_COUNTER, SESSION_ID_SEED};
use crate::server_metrics;
use std::sync::Arc;
use std::sync::atomic::Ordering;

/// Releases per-session lifecycle counters (registry entry, per-IP rate-limit
/// slot, and the `sessions_active` gauge) exactly once — on the normal teardown
/// path via `release()`, or on an unwind or abort via `Drop`. Held from the
/// moment the slots are taken, before there is a session to register.
pub(crate) struct SessionCounters {
    pub(crate) engine: EngineRef,
    pub(crate) id: Arc<str>,
    pub(crate) owner_server_id: u64,
    pub(crate) peer_ip: std::net::IpAddr,
    pub(crate) metrics: Arc<server_metrics::ServerMetrics>,
    pub(crate) released: bool,
}

impl SessionCounters {
    /// Takes the `sessions_active` slot of a connection whose per-IP slot is
    /// already held. Also returns how many sessions were active before it.
    pub(super) fn take(
        engine: EngineRef,
        owner_server_id: u64,
        peer_ip: std::net::IpAddr,
        metrics: Arc<server_metrics::ServerMetrics>,
    ) -> (Self, u64) {
        let id = format!(
            "sess-{:016x}",
            SESSION_ID_COUNTER.fetch_add(1, Ordering::Relaxed) ^ *SESSION_ID_SEED
        )
        .into();
        let previous = metrics.sessions_active.fetch_add(1, Ordering::SeqCst);
        let counters = Self {
            engine,
            id,
            owner_server_id,
            peer_ip,
            metrics,
            released: false,
        };
        (counters, previous)
    }

    pub(crate) fn release(&mut self) {
        if self.released {
            return;
        }
        self.released = true;
        self.engine.sessions.remove(&self.id);
        self.engine
            .limiter
            .release_per_ip_session(self.owner_server_id, self.peer_ip);
        self.metrics.sessions_active.fetch_sub(1, Ordering::SeqCst);
    }
}

impl Drop for SessionCounters {
    fn drop(&mut self) {
        self.release();
    }
}
