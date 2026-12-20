//! Per-IP and per-prefix rate limiting for abuse resistance (P0-D, Phase 3).
//! P1-5: Stream-open and datagram ingress token buckets.

use dashmap::DashMap;
use once_cell::sync::Lazy;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

/// Rate-limit map key scoped to an owning server instance, so two
/// `ServerHandle`s in one process never share per-IP/per-prefix budgets (a
/// burst against one server must not throttle or exhaust the other's limits).
/// Keyed by `IpAddr` (Copy) so per-datagram lookups never allocate.
pub(super) type ScopedKey = (u64, IpAddr);

pub(super) static PER_IP_SESSIONS: Lazy<DashMap<ScopedKey, AtomicU64>> = Lazy::new(DashMap::new);
pub(super) static PER_PREFIX_SESSIONS: Lazy<DashMap<ScopedKey, AtomicU64>> =
    Lazy::new(DashMap::new);

/// Token bucket entry: (mutex(tokens, last_refill), rate_per_sec, burst).
pub(super) type BucketEntry = (std::sync::Mutex<(f64, Instant)>, f64, f64);

/// Backstop for each token-bucket table, on top of the idle sweep. A table at
/// this size sends new keys to the per-server overflow bucket instead of
/// growing. A per-table lock orders first admissions at the boundary.
pub(super) const MAX_BUCKETS_PER_TABLE: usize = 65_536;

/// One token-bucket table: per-key buckets plus one shared overflow bucket per
/// server for keys that arrive once the table is full.
pub(super) struct BucketTable {
    pub(super) map: DashMap<ScopedKey, BucketEntry>,
    pub(super) overflow: DashMap<u64, BucketEntry>,
    pub(super) cap: usize,
    insertion: std::sync::Mutex<()>,
    #[cfg(test)]
    pub(super) overflow_hits: AtomicU64,
}

impl BucketTable {
    pub(super) fn with_cap(cap: usize) -> Self {
        Self {
            map: DashMap::new(),
            overflow: DashMap::new(),
            cap,
            insertion: std::sync::Mutex::new(()),
            #[cfg(test)]
            overflow_hits: AtomicU64::new(0),
        }
    }

    pub(super) fn new() -> Self {
        Self::with_cap(MAX_BUCKETS_PER_TABLE)
    }

    pub(super) fn try_acquire(
        &self,
        server_id: u64,
        peer_ip: IpAddr,
        rate_per_sec: f64,
        burst: f64,
    ) -> bool {
        let key = (server_id, bucket_key(peer_ip));
        let new_bucket = || {
            (
                std::sync::Mutex::new((burst, Instant::now())),
                rate_per_sec,
                burst,
            )
        };
        if let Some(entry) = self.map.get(&key) {
            return take_token(&entry);
        }
        // Hits never take this lock. Serialize misses only, with no shard
        // guard held on entry or while reading the table length. Another
        // worker may have assigned this exact key the last primary slot.
        let insertion = self.insertion.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(entry) = self.map.get(&key) {
            drop(insertion);
            return take_token(&entry);
        }
        if self.map.len() >= self.cap {
            #[cfg(test)]
            self.overflow_hits.fetch_add(1, Ordering::Relaxed);
            let entry = self.overflow.entry(server_id).or_insert_with(new_bucket);
            drop(insertion);
            return take_token(&entry);
        }
        let entry = self.map.entry(key).or_insert_with(new_bucket);
        drop(insertion);
        take_token(&entry)
    }

    // Exception (P1): a bucket is evicted by age, not by refill. With shipped
    // defaults every bucket refills within 2.5 s, far under the 300 s idle
    // sweep, so eviction is exact; only operator rates with burst/rate over
    // 300 s overshoot, by at most one partial burst per sweep. Keeping buckets
    // longer would push new IPs into the shared overflow bucket at the 65,536
    // cap (proposal-p4 4.51, declined 2026-12-18). Expires when a deployment
    // needs refill times over the sweep.
    pub(super) fn sweep(&self, now: Instant, max_idle_secs: f64) {
        let retain = |v: &BucketEntry| -> bool {
            let guard = v.0.lock().unwrap_or_else(|e| e.into_inner());
            now.duration_since(guard.1).as_secs_f64() < max_idle_secs
        };
        self.map.retain(|_, v| retain(v));
        self.overflow.retain(|_, v| retain(v));
    }

    pub(super) fn remove_server(&self, server_id: u64) {
        self.map.retain(|k, _| k.0 != server_id);
        self.overflow.remove(&server_id);
    }

    pub(super) fn owner_count(&self, server_id: u64) -> usize {
        self.map.iter().filter(|e| e.key().0 == server_id).count()
            + usize::from(self.overflow.contains_key(&server_id))
    }

    #[cfg(test)]
    pub(super) fn clear(&self) {
        self.map.clear();
        self.overflow.clear();
    }
}

pub(super) static HANDSHAKE_BUCKETS: Lazy<BucketTable> = Lazy::new(BucketTable::new);
pub(super) static STREAM_BUCKETS: Lazy<BucketTable> = Lazy::new(BucketTable::new);
pub(super) static DGRAM_BUCKETS: Lazy<BucketTable> = Lazy::new(BucketTable::new);

pub(super) const DEFAULT_HANDSHAKES_BURST_PER_IP: u64 = 40;
pub(super) const DEFAULT_HANDSHAKES_BURST_PER_PREFIX: u64 = 100;
pub(super) const DEFAULT_HANDSHAKES_PER_SEC: f64 = 20.0;
pub(super) const DEFAULT_HANDSHAKES_BURST: f64 = 40.0;
pub(super) const DEFAULT_STREAMS_PER_SEC: f64 = 200.0;
pub(super) const DEFAULT_STREAMS_BURST: f64 = 400.0;
pub(super) const DEFAULT_DATAGRAMS_PER_SEC: f64 = 2000.0;
pub(super) const DEFAULT_DATAGRAMS_BURST: f64 = 5000.0;

/// Parsed rate limit configuration from JS options.
#[derive(Clone, Debug)]
pub struct RateLimits {
    pub handshakes_burst_per_ip: u64,
    pub handshakes_burst_per_prefix: u64,
    pub handshakes_per_sec: f64,
    pub handshakes_burst: f64,
    pub streams_per_sec: f64,
    pub streams_burst: f64,
    pub datagrams_per_sec: f64,
    pub datagrams_burst: f64,
}

impl Default for RateLimits {
    fn default() -> Self {
        Self {
            handshakes_burst_per_ip: DEFAULT_HANDSHAKES_BURST_PER_IP,
            handshakes_burst_per_prefix: DEFAULT_HANDSHAKES_BURST_PER_PREFIX,
            handshakes_per_sec: DEFAULT_HANDSHAKES_PER_SEC,
            handshakes_burst: DEFAULT_HANDSHAKES_BURST,
            streams_per_sec: DEFAULT_STREAMS_PER_SEC,
            streams_burst: DEFAULT_STREAMS_BURST,
            datagrams_per_sec: DEFAULT_DATAGRAMS_PER_SEC,
            datagrams_burst: DEFAULT_DATAGRAMS_BURST,
        }
    }
}

/// A `*PerSec` rate: absent is `None`; present must be a finite, non-negative
/// number (fractional rates are fine). NaN would hard-block all traffic and
/// Infinity would disable the limiter, so neither may slip through.
pub(super) fn rate_field(
    v: &serde_json::Value,
    key: &str,
) -> std::result::Result<Option<f64>, String> {
    let Some(raw) = v.get(key) else {
        return Ok(None);
    };
    match raw.as_f64() {
        Some(n) if n.is_finite() && n >= 0.0 => Ok(Some(n)),
        _ => Err(format!(
            "E_INVALID_ARGUMENT: rateLimits.{key} must be >= 0, got {raw}"
        )),
    }
}

/// A burst: absent is `None`; present must be a non-negative integer (a
/// token count).
pub(super) fn burst_field(
    v: &serde_json::Value,
    key: &str,
) -> std::result::Result<Option<u64>, String> {
    let Some(raw) = v.get(key) else {
        return Ok(None);
    };
    raw.as_u64().map(Some).ok_or_else(|| {
        format!("E_INVALID_ARGUMENT: rateLimits.{key} must be an integer >= 0, got {raw}")
    })
}

impl RateLimits {
    /// Parse a `rateLimits` JSON object. Absent fields keep their defaults; a
    /// present field outside its range is an `E_INVALID_ARGUMENT` error rather
    /// than a silently substituted default. The TypeScript layer rejects the
    /// same inputs first.
    pub fn from_json(json: &str) -> std::result::Result<Self, String> {
        let v: serde_json::Value = serde_json::from_str(json)
            .map_err(|e| format!("E_INVALID_ARGUMENT: rateLimits must be a JSON object: {e}"))?;
        if !v.is_object() {
            return Err("E_INVALID_ARGUMENT: rateLimits must be an object".to_string());
        }
        let mut rl = Self::default();
        // Public API: handshakesBurst drives both the per-IP burst and the
        // token bucket. Compat: handshakesBurstTokens is the fallback.
        let handshakes_burst = match burst_field(&v, "handshakesBurst")? {
            Some(n) => Some(n),
            None => burst_field(&v, "handshakesBurstTokens")?,
        };
        if let Some(n) = handshakes_burst {
            rl.handshakes_burst = n as f64;
            if v.get("handshakesBurst").is_some() {
                rl.handshakes_burst_per_ip = n;
            }
        }
        if let Some(n) = burst_field(&v, "handshakesBurstPerPrefix")? {
            rl.handshakes_burst_per_prefix = n;
        }
        if let Some(n) = rate_field(&v, "handshakesPerSec")? {
            rl.handshakes_per_sec = n;
        }
        if let Some(n) = rate_field(&v, "streamsPerSec")? {
            rl.streams_per_sec = n;
        }
        if let Some(n) = burst_field(&v, "streamsBurst")? {
            rl.streams_burst = n as f64;
        }
        if let Some(n) = rate_field(&v, "datagramsPerSec")? {
            rl.datagrams_per_sec = n;
        }
        if let Some(n) = burst_field(&v, "datagramsBurst")? {
            rl.datagrams_burst = n as f64;
        }
        Ok(rl)
    }
}

/// The /64 of an IPv6 address as a masked address.
pub(super) fn v6_slash64(a: Ipv6Addr) -> IpAddr {
    let s = a.segments();
    IpAddr::V6(Ipv6Addr::new(s[0], s[1], s[2], s[3], 0, 0, 0, 0))
}

/// The /24 (IPv4) or /64 (IPv6) prefix as a masked address, allocation-free.
/// An IPv4-mapped IPv6 address (what a dual-stack socket reports for an IPv4
/// peer) counts as its IPv4 address. Prefixes live only as
/// `PER_PREFIX_SESSIONS` keys (a separate map), so a masked address can never
/// collide with a literal peer address.
pub fn ip_prefix(peer_ip: IpAddr) -> IpAddr {
    match peer_ip.to_canonical() {
        IpAddr::V4(a) => {
            let o = a.octets();
            IpAddr::V4(Ipv4Addr::new(o[0], o[1], o[2], 0))
        }
        IpAddr::V6(a) => v6_slash64(a),
    }
}

/// Key for the per-IP token buckets: IPv4 per address, IPv6 per /64 (a single
/// client routinely holds a whole /64 and can rotate through it for free, so a
/// per-address bucket would never limit it). Mapped IPv4 is plain IPv4.
pub(super) fn bucket_key(peer_ip: IpAddr) -> IpAddr {
    match peer_ip.to_canonical() {
        IpAddr::V4(a) => IpAddr::V4(a),
        IpAddr::V6(a) => v6_slash64(a),
    }
}

/// Check if this IP (and its prefix) can accept a new session. Returns true if allowed.
/// Increments both per-IP and per-prefix counters; caller must call release_per_ip_session when session closes.
pub fn try_acquire_per_ip_session(server_id: u64, peer_ip: IpAddr, burst_limit: u64) -> bool {
    try_acquire_per_ip_session_with_prefix(
        server_id,
        peer_ip,
        burst_limit,
        DEFAULT_HANDSHAKES_BURST_PER_PREFIX,
    )
}

mod acquire;
pub use acquire::*;

#[cfg(test)]
#[path = "rate_limit_tests.rs"]
mod tests;
