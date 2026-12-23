//! Rate-limiter token acquisition, session caps, and cleanup entry points.

use super::*;
use crate::engine::EngineRef;
use std::sync::Arc;
use std::time::Duration;

const SWEEP_INTERVAL: Duration = Duration::from_secs(60);
/// How long a token bucket may go unused before a sweep drops it.
const MAX_IDLE_SECS: f64 = 300.0;

pub(super) fn take_token(entry: &BucketEntry) -> bool {
    let (rate_per_sec, burst) = (entry.1, entry.2);
    let mut guard = entry.0.lock().unwrap_or_else(|e| e.into_inner());
    let (tokens, last) = *guard;
    let now = Instant::now();
    let elapsed = now.duration_since(last).as_secs_f64();
    let refill = rate_per_sec * elapsed;
    let tokens = (tokens + refill).min(burst);
    if tokens >= 1.0 {
        *guard = (tokens - 1.0, now);
        true
    } else {
        false
    }
}

impl RateLimiter {
    /// Starts the engine's sweep of idle entries, once, with its first server.
    /// The task holds no reference to the engine between sweeps, so it ends
    /// with it.
    pub(crate) fn start_sweeper(engine: &EngineRef) {
        engine.limiter.sweeper.call_once(|| {
            let engine_ref = Arc::downgrade(engine);
            engine.server_runtime().spawn(async move {
                let mut interval = tokio::time::interval(SWEEP_INTERVAL);
                loop {
                    interval.tick().await;
                    let Some(engine) = engine_ref.upgrade() else {
                        break;
                    };
                    engine.limiter.cleanup_stale_entries(MAX_IDLE_SECS);
                }
            });
        });
    }

    pub fn try_acquire_per_ip_session_with_prefix(
        &self,
        server_id: u64,
        peer_ip: IpAddr,
        burst_limit: u64,
        prefix_burst_limit: u64,
    ) -> bool {
        // A limit of 0 admits nothing, the same as a zero-size token bucket. The
        // defaults live in `RateLimits::default`, not here.
        let burst = burst_limit;
        let prefix_burst = prefix_burst_limit;
        // A denied session has no later close to reclaim an empty map entry.
        if burst == 0 || prefix_burst == 0 {
            return false;
        }
        let peer_ip = peer_ip.to_canonical();
        let prefix = ip_prefix(peer_ip);

        let ip_ok = self
            .per_ip
            .entry((server_id, peer_ip))
            .or_insert_with(|| AtomicU64::new(0))
            .try_update(Ordering::SeqCst, Ordering::SeqCst, |n| {
                if n < burst { Some(n + 1) } else { None }
            })
            .is_ok();
        if !ip_ok {
            return false;
        }

        let prefix_ok = self
            .per_prefix
            .entry((server_id, prefix))
            .or_insert_with(|| AtomicU64::new(0))
            .try_update(Ordering::SeqCst, Ordering::SeqCst, |n| {
                if n < prefix_burst { Some(n + 1) } else { None }
            })
            .is_ok();
        if !prefix_ok {
            self.release_per_ip_session_inner(server_id, peer_ip);
            return false;
        }
        true
    }

    pub(super) fn release_per_ip_session_inner(&self, server_id: u64, peer_ip: IpAddr) {
        let peer_ip = peer_ip.to_canonical();
        let key = (server_id, peer_ip);
        if let Some(entry) = self.per_ip.get(&key) {
            let prev = entry
                .try_update(Ordering::SeqCst, Ordering::SeqCst, |n| {
                    Some(n.saturating_sub(1))
                })
                .unwrap_or(0);
            if prev <= 1 {
                drop(entry);
                // Only remove if still zero: a concurrent acquire may have
                // incremented between the decrement above and here — removing then
                // would drop a live counter (undercount = permissive limit).
                self.per_ip
                    .remove_if(&key, |_, v| v.load(Ordering::SeqCst) == 0);
            }
        }
    }

    pub(super) fn release_per_prefix_session_inner(&self, server_id: u64, prefix: IpAddr) {
        let key = (server_id, prefix);
        if let Some(entry) = self.per_prefix.get(&key) {
            let prev = entry
                .try_update(Ordering::SeqCst, Ordering::SeqCst, |n| {
                    Some(n.saturating_sub(1))
                })
                .unwrap_or(0);
            if prev <= 1 {
                drop(entry);
                self.per_prefix
                    .remove_if(&key, |_, v| v.load(Ordering::SeqCst) == 0);
            }
        }
    }

    /// Release a session for this IP. Call when session closes.
    pub fn release_per_ip_session(&self, server_id: u64, peer_ip: IpAddr) {
        let prefix = ip_prefix(peer_ip);
        self.release_per_ip_session_inner(server_id, peer_ip);
        self.release_per_prefix_session_inner(server_id, prefix);
    }

    /// Try to acquire one token for opening a stream from this IP. Returns false if rate limited.
    pub fn try_acquire_stream_open(
        &self,
        server_id: u64,
        peer_ip: IpAddr,
        rate: f64,
        burst: f64,
    ) -> bool {
        self.streams.try_acquire(server_id, peer_ip, rate, burst)
    }

    /// Try to acquire one token for datagram ingress from this IP. Returns false if rate limited.
    pub fn try_acquire_datagram_ingress(
        &self,
        server_id: u64,
        peer_ip: IpAddr,
        rate: f64,
        burst: f64,
    ) -> bool {
        self.datagrams.try_acquire(server_id, peer_ip, rate, burst)
    }

    /// Try to acquire one token for a handshake from this IP. Returns false if rate limited.
    pub fn try_acquire_handshake(
        &self,
        server_id: u64,
        peer_ip: IpAddr,
        rate: f64,
        burst: f64,
    ) -> bool {
        self.handshakes.try_acquire(server_id, peer_ip, rate, burst)
    }

    /// Remove stale entries from token buckets and zero-count session counters.
    /// Call periodically (e.g. every 60s) to prevent unbounded memory growth.
    pub fn cleanup_stale_entries(&self, max_idle_secs: f64) {
        let now = Instant::now();
        self.handshakes.sweep(now, max_idle_secs);
        self.streams.sweep(now, max_idle_secs);
        self.datagrams.sweep(now, max_idle_secs);
        self.per_ip.retain(|_, v| v.load(Ordering::SeqCst) > 0);
        self.per_prefix.retain(|_, v| v.load(Ordering::SeqCst) > 0);
    }

    /// Remove **all** rate-limiter entries owned by `server_id`.
    /// Call when a server is closed so no stale entries linger in the shared maps.
    pub fn cleanup_server_entries(&self, server_id: u64) {
        self.per_ip.retain(|k, _| k.0 != server_id);
        self.per_prefix.retain(|k, _| k.0 != server_id);
        self.handshakes.remove_server(server_id);
        self.streams.remove_server(server_id);
        self.datagrams.remove_server(server_id);
    }

    /// Count all rate-limit entries still owned by one server instance.
    /// The count is diagnostic-only; cleanup remains the authoritative close path.
    pub fn owner_entry_count(&self, server_id: u64) -> usize {
        self.per_ip
            .iter()
            .filter(|entry| entry.key().0 == server_id)
            .count()
            + self
                .per_prefix
                .iter()
                .filter(|entry| entry.key().0 == server_id)
                .count()
            + self.handshakes.owner_count(server_id)
            + self.streams.owner_count(server_id)
            + self.datagrams.owner_count(server_id)
    }

    /// Check if this IP (and its prefix) can accept a new session. Returns true if allowed.
    /// Increments both per-IP and per-prefix counters; caller must call release_per_ip_session when session closes.
    pub fn try_acquire_per_ip_session(
        &self,
        server_id: u64,
        peer_ip: IpAddr,
        burst_limit: u64,
    ) -> bool {
        self.try_acquire_per_ip_session_with_prefix(
            server_id,
            peer_ip,
            burst_limit,
            DEFAULT_HANDSHAKES_BURST_PER_PREFIX,
        )
    }
}
