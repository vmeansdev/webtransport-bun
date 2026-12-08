use std::borrow::Cow;
use std::cell::RefCell;
use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::rc::Rc;

use web_time::{Duration, Instant};

const HOST_TIMER_MAX_MS: u64 = i32::MAX as u64;
const RATE_LIMIT_FP_SCALE: u128 = 1_000_000;
const MIN_RATE_LIMIT_BUCKET_CAP: usize = 64;

/// Per-IP buckets alone are trivially defeated: a single /24 gives an attacker
/// 256 addresses and a /64 gives more than any bucket map could hold. Requests
/// therefore also draw from a bucket shared by everyone in the same aggregate,
/// /24 for IPv4 and /64 for IPv6 — the smallest blocks routinely allocated to
/// one customer, so aggregating them rarely groups unrelated tenants.
const IPV4_AGGREGATE_PREFIX_BITS: u32 = 24;
const IPV6_AGGREGATE_PREFIX_BITS: u32 = 64;

/// How much more traffic an aggregate may draw than a single address. Set so a
/// legitimately busy prefix (a NAT gateway, a mobile carrier block) is not
/// throttled to one host's budget, while a spray across the block still hits a
/// ceiling far below `hosts × per-IP rate`.
const AGGREGATE_RATE_MULTIPLIER: u32 = 8;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WasmLimits {
    pub max_sessions: usize,
    pub max_handshakes_in_flight: usize,
    pub max_streams_per_session_bidi: usize,
    pub max_streams_per_session_uni: usize,
    pub max_streams_global: usize,
    pub max_datagram_size: usize,
    pub max_queued_bytes_global: usize,
    pub max_queued_bytes_per_session: usize,
    pub max_queued_bytes_per_stream: usize,
    pub backpressure_timeout_ms: u64,
    pub handshake_timeout_ms: u64,
    pub idle_timeout_ms: u64,
}

impl Default for WasmLimits {
    fn default() -> Self {
        Self {
            max_sessions: 2000,
            max_handshakes_in_flight: 200,
            max_streams_per_session_bidi: 200,
            max_streams_per_session_uni: 200,
            max_streams_global: 50_000,
            max_datagram_size: 1200,
            max_queued_bytes_global: 512 * 1024 * 1024,
            max_queued_bytes_per_session: 2 * 1024 * 1024,
            max_queued_bytes_per_stream: 256 * 1024,
            backpressure_timeout_ms: 5_000,
            handshake_timeout_ms: 10_000,
            idle_timeout_ms: 60_000,
        }
    }
}

impl WasmLimits {
    pub fn validate(&self) -> Result<(), String> {
        // The stream and queued-byte caps may be 0 (refuse everything), as on
        // native; see LIMIT_FLOORS in packages/webtransport/src/limit-ranges.ts.
        let positive_usize = [
            ("maxSessions", self.max_sessions),
            ("maxHandshakesInFlight", self.max_handshakes_in_flight),
            ("maxDatagramSize", self.max_datagram_size),
        ];
        for (name, value) in positive_usize {
            if value == 0 {
                return Err(format!("E_INTERNAL: {name} must be a positive integer"));
            }
        }
        let positive_u64 = [
            ("backpressureTimeoutMs", self.backpressure_timeout_ms),
            ("handshakeTimeoutMs", self.handshake_timeout_ms),
            ("idleTimeoutMs", self.idle_timeout_ms),
        ];
        for (name, value) in positive_u64 {
            if value == 0 {
                return Err(format!("E_INTERNAL: {name} must be a positive integer"));
            }
            if value > HOST_TIMER_MAX_MS {
                return Err(format!(
                    "E_INTERNAL: {name} exceeds the supported host timer range"
                ));
            }
        }
        if self.max_queued_bytes_per_stream > self.max_queued_bytes_per_session {
            return Err(
                "E_INTERNAL: maxQueuedBytesPerStream must be <= maxQueuedBytesPerSession"
                    .to_string(),
            );
        }
        if self.max_queued_bytes_per_session > self.max_queued_bytes_global {
            return Err(
                "E_INTERNAL: maxQueuedBytesPerSession must be <= maxQueuedBytesGlobal".to_string(),
            );
        }
        if self.max_streams_per_session_bidi > self.max_streams_global {
            return Err(
                "E_INTERNAL: maxStreamsPerSessionBidi must be <= maxStreamsGlobal".to_string(),
            );
        }
        if self.max_streams_per_session_uni > self.max_streams_global {
            return Err(
                "E_INTERNAL: maxStreamsPerSessionUni must be <= maxStreamsGlobal".to_string(),
            );
        }
        if self.handshake_timeout_ms > self.idle_timeout_ms {
            return Err("E_INTERNAL: handshakeTimeoutMs must be <= idleTimeoutMs".to_string());
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WasmRateLimits {
    pub handshakes_per_sec: u32,
    pub handshakes_burst: u32,
    pub stream_opens_per_sec: u32,
    pub stream_opens_burst: u32,
    pub datagrams_ingress_per_sec: u32,
    pub datagrams_ingress_burst: u32,
}

impl Default for WasmRateLimits {
    fn default() -> Self {
        Self {
            handshakes_per_sec: 20,
            handshakes_burst: 40,
            stream_opens_per_sec: 200,
            stream_opens_burst: 400,
            datagrams_ingress_per_sec: 2000,
            datagrams_ingress_burst: 5000,
        }
    }
}

impl WasmRateLimits {
    pub fn validate(&self) -> Result<(), String> {
        let positive = [
            ("rateLimits.handshakesPerSec", self.handshakes_per_sec),
            ("rateLimits.handshakesBurst", self.handshakes_burst),
            ("rateLimits.streamOpensPerSec", self.stream_opens_per_sec),
            ("rateLimits.streamOpensBurst", self.stream_opens_burst),
            (
                "rateLimits.datagramsIngressPerSec",
                self.datagrams_ingress_per_sec,
            ),
            (
                "rateLimits.datagramsIngressBurst",
                self.datagrams_ingress_burst,
            ),
        ];
        for (name, value) in positive {
            if value == 0 {
                return Err(format!("E_INTERNAL: {name} must be a positive integer"));
            }
        }
        if self.handshakes_burst < self.handshakes_per_sec {
            return Err(
                "E_INTERNAL: rateLimits.handshakesBurst must be >= rateLimits.handshakesPerSec"
                    .to_string(),
            );
        }
        if self.stream_opens_burst < self.stream_opens_per_sec {
            return Err(
                "E_INTERNAL: rateLimits.streamOpensBurst must be >= rateLimits.streamOpensPerSec"
                    .to_string(),
            );
        }
        if self.datagrams_ingress_burst < self.datagrams_ingress_per_sec {
            return Err(
                "E_INTERNAL: rateLimits.datagramsIngressBurst must be >= rateLimits.datagramsIngressPerSec"
                    .to_string(),
            );
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum RateLimitDimension {
    Handshake,
    StreamOpen,
    DatagramIngress,
}

impl RateLimitDimension {
    fn error_label(self) -> &'static str {
        match self {
            Self::Handshake => "handshakes",
            Self::StreamOpen => "streamOpens",
            Self::DatagramIngress => "datagramsIngress",
        }
    }

    fn bucket_config(self, limits: &WasmRateLimits) -> TokenBucketConfig {
        match self {
            Self::Handshake => TokenBucketConfig {
                rate_per_sec: limits.handshakes_per_sec,
                burst: limits.handshakes_burst,
            },
            Self::StreamOpen => TokenBucketConfig {
                rate_per_sec: limits.stream_opens_per_sec,
                burst: limits.stream_opens_burst,
            },
            Self::DatagramIngress => TokenBucketConfig {
                rate_per_sec: limits.datagrams_ingress_per_sec,
                burst: limits.datagrams_ingress_burst,
            },
        }
    }

    /// Budget for the shared /24 or /64 bucket: the per-IP budget scaled up so
    /// a busy prefix is not held to one address's rate.
    fn aggregate_bucket_config(self, limits: &WasmRateLimits) -> TokenBucketConfig {
        let config = self.bucket_config(limits);
        TokenBucketConfig {
            rate_per_sec: config
                .rate_per_sec
                .saturating_mul(AGGREGATE_RATE_MULTIPLIER),
            burst: config.burst.saturating_mul(AGGREGATE_RATE_MULTIPLIER),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RateLimitSnapshot {
    pub bucket_count: usize,
    /// Live /24 and /64 aggregate buckets.
    pub prefix_bucket_count: usize,
    pub rate_limited_handshake_count: u64,
    pub rate_limited_stream_open_count: u64,
    pub rate_limited_datagram_ingress_count: u64,
    /// Subset of the above that the aggregate bucket rejected rather than the
    /// per-IP one — tells an operator a spray across a block is in progress.
    pub rate_limited_by_prefix_count: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct PeerKey(IpAddr);

impl PeerKey {
    fn from_socket_addr(addr: SocketAddr) -> Self {
        match addr.ip() {
            IpAddr::V4(ip) => Self(IpAddr::V4(ip)),
            IpAddr::V6(ip) => match ip.to_ipv4_mapped() {
                Some(mapped) => Self(IpAddr::V4(mapped)),
                None => Self(IpAddr::V6(ip)),
            },
        }
    }

    /// Network address of the aggregate this peer belongs to.
    fn aggregate(self) -> PrefixKey {
        match self.0 {
            IpAddr::V4(ip) => {
                let mask = (!0u32) << (32 - IPV4_AGGREGATE_PREFIX_BITS);
                PrefixKey(IpAddr::V4((u32::from(ip) & mask).into()))
            }
            IpAddr::V6(ip) => {
                let mask = (!0u128) << (128 - IPV6_AGGREGATE_PREFIX_BITS);
                PrefixKey(IpAddr::V6((u128::from(ip) & mask).into()))
            }
        }
    }
}

/// The /24 or /64 an address falls in. Distinct from [`PeerKey`] so the two
/// bucket maps can never be confused for one another.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct PrefixKey(IpAddr);

#[derive(Clone, Copy, Debug)]
struct TokenBucketConfig {
    rate_per_sec: u32,
    burst: u32,
}

#[derive(Clone, Debug)]
struct TokenBucketState {
    tokens_fp: u128,
    last_refill: Instant,
}

impl TokenBucketState {
    fn new(now: Instant, config: TokenBucketConfig) -> Self {
        Self {
            tokens_fp: u128::from(config.burst) * RATE_LIMIT_FP_SCALE,
            last_refill: now,
        }
    }

    /// Refill, then report whether a token is available without taking it.
    /// Split from [`Self::spend`] so a request that must satisfy several
    /// buckets can check them all before charging any.
    fn peek(&mut self, now: Instant, config: TokenBucketConfig) -> bool {
        self.refill(now, config);
        self.tokens_fp >= RATE_LIMIT_FP_SCALE
    }

    /// Take the token a preceding [`Self::peek`] found.
    fn spend(&mut self) {
        self.tokens_fp = self.tokens_fp.saturating_sub(RATE_LIMIT_FP_SCALE);
    }

    fn refill(&mut self, now: Instant, config: TokenBucketConfig) {
        let elapsed = now
            .checked_duration_since(self.last_refill)
            .unwrap_or_default();
        if elapsed.is_zero() {
            return;
        }
        let elapsed_nanos = elapsed.as_nanos();
        let refill_fp = elapsed_nanos
            .saturating_mul(u128::from(config.rate_per_sec))
            .saturating_mul(RATE_LIMIT_FP_SCALE)
            / 1_000_000_000;
        if refill_fp == 0 {
            return;
        }
        let max_tokens = u128::from(config.burst) * RATE_LIMIT_FP_SCALE;
        self.tokens_fp = self.tokens_fp.saturating_add(refill_fp).min(max_tokens);
        self.last_refill = now;
    }
}

#[derive(Clone, Debug)]
struct PeerBucket {
    handshakes: TokenBucketState,
    stream_opens: TokenBucketState,
    datagrams_ingress: TokenBucketState,
    owner_count: usize,
    last_touched: Instant,
}

impl PeerBucket {
    fn new(now: Instant, rate_limits: &WasmRateLimits) -> Self {
        Self::with_config(now, rate_limits, RateLimitDimension::bucket_config)
    }

    /// A fresh aggregate bucket, starting at the (larger) aggregate burst so a
    /// prefix's first requests are not charged against a single host's budget.
    fn new_aggregate(now: Instant, rate_limits: &WasmRateLimits) -> Self {
        Self::with_config(
            now,
            rate_limits,
            RateLimitDimension::aggregate_bucket_config,
        )
    }

    fn with_config(
        now: Instant,
        rate_limits: &WasmRateLimits,
        config: fn(RateLimitDimension, &WasmRateLimits) -> TokenBucketConfig,
    ) -> Self {
        Self {
            handshakes: TokenBucketState::new(
                now,
                config(RateLimitDimension::Handshake, rate_limits),
            ),
            stream_opens: TokenBucketState::new(
                now,
                config(RateLimitDimension::StreamOpen, rate_limits),
            ),
            datagrams_ingress: TokenBucketState::new(
                now,
                config(RateLimitDimension::DatagramIngress, rate_limits),
            ),
            owner_count: 0,
            last_touched: now,
        }
    }

    fn bucket_mut(&mut self, dimension: RateLimitDimension) -> &mut TokenBucketState {
        match dimension {
            RateLimitDimension::Handshake => &mut self.handshakes,
            RateLimitDimension::StreamOpen => &mut self.stream_opens,
            RateLimitDimension::DatagramIngress => &mut self.datagrams_ingress,
        }
    }
}

#[derive(Debug)]
pub struct PeerRateLimiter {
    rate_limits: WasmRateLimits,
    idle_ttl: Duration,
    max_buckets: usize,
    buckets: HashMap<PeerKey, PeerBucket>,
    prefix_buckets: HashMap<PrefixKey, PeerBucket>,
    connection_owners: HashMap<u32, PeerKey>,
    rate_limited_handshake_count: u64,
    rate_limited_stream_open_count: u64,
    rate_limited_datagram_ingress_count: u64,
    rate_limited_by_prefix_count: u64,
    /// Entries visited by eviction passes (tests assert the hot path is 0).
    #[cfg(test)]
    eviction_visits: usize,
}

impl PeerRateLimiter {
    pub fn new(rate_limits: WasmRateLimits, limits: &WasmLimits) -> Result<Self, String> {
        limits.validate()?;
        rate_limits.validate()?;
        Ok(Self {
            rate_limits,
            idle_ttl: Duration::from_millis(limits.idle_timeout_ms),
            max_buckets: Self::bucket_cap(limits),
            buckets: HashMap::new(),
            prefix_buckets: HashMap::new(),
            connection_owners: HashMap::new(),
            rate_limited_handshake_count: 0,
            rate_limited_stream_open_count: 0,
            rate_limited_datagram_ingress_count: 0,
            rate_limited_by_prefix_count: 0,
            #[cfg(test)]
            eviction_visits: 0,
        })
    }

    pub fn check(
        &mut self,
        now: Instant,
        source: SocketAddr,
        dimension: RateLimitDimension,
    ) -> Result<(), String> {
        self.check_peer(now, PeerKey::from_socket_addr(source), dimension)
    }

    pub fn check_connection(
        &mut self,
        now: Instant,
        conn: u32,
        dimension: RateLimitDimension,
    ) -> Result<(), String> {
        let Some(peer) = self.connection_owners.get(&conn).copied() else {
            return Err(format!(
                "E_INTERNAL: missing peer ownership for {} rate limiting",
                dimension.error_label()
            ));
        };
        self.check_peer(now, peer, dimension)
    }

    pub fn attach_connection(
        &mut self,
        conn: u32,
        source: SocketAddr,
        now: Instant,
    ) -> Result<(), String> {
        if let Some(previous) = self.connection_owners.remove(&conn) {
            self.decrement_owner(previous, now);
        }
        let peer = PeerKey::from_socket_addr(source);
        let bucket = self.ensure_bucket(now, peer, RateLimitDimension::Handshake)?;
        bucket.owner_count = bucket.owner_count.saturating_add(1);
        bucket.last_touched = now;
        // The aggregate bucket is pinned by live connections too, so an active
        // prefix cannot idle out and hand an attacker a fresh full bucket.
        self.ensure_prefix_bucket(now, peer.aggregate(), RateLimitDimension::Handshake)?;
        if let Some(bucket) = self.prefix_buckets.get_mut(&peer.aggregate()) {
            bucket.owner_count = bucket.owner_count.saturating_add(1);
            bucket.last_touched = now;
        }
        self.connection_owners.insert(conn, peer);
        Ok(())
    }

    pub fn release_connection(&mut self, conn: u32, now: Instant) {
        if let Some(peer) = self.connection_owners.remove(&conn) {
            self.decrement_owner(peer, now);
        }
    }

    pub fn snapshot(&self) -> RateLimitSnapshot {
        RateLimitSnapshot {
            bucket_count: self.buckets.len(),
            prefix_bucket_count: self.prefix_buckets.len(),
            rate_limited_handshake_count: self.rate_limited_handshake_count,
            rate_limited_stream_open_count: self.rate_limited_stream_open_count,
            rate_limited_datagram_ingress_count: self.rate_limited_datagram_ingress_count,
            rate_limited_by_prefix_count: self.rate_limited_by_prefix_count,
        }
    }

    pub fn clear(&mut self) {
        self.buckets.clear();
        self.prefix_buckets.clear();
        self.connection_owners.clear();
    }

    fn bucket_cap(limits: &WasmLimits) -> usize {
        limits
            .max_sessions
            .saturating_mul(2)
            .max(limits.max_handshakes_in_flight.saturating_mul(2))
            .max(MIN_RATE_LIMIT_BUCKET_CAP)
    }

    fn check_peer(
        &mut self,
        now: Instant,
        peer: PeerKey,
        dimension: RateLimitDimension,
    ) -> Result<(), String> {
        let peer_config = dimension.bucket_config(&self.rate_limits);
        let prefix_config = dimension.aggregate_bucket_config(&self.rate_limits);

        // Both the per-IP bucket and the aggregate it belongs to must have a
        // token. They are refilled and peeked before either is charged, so a
        // rejected request never leaves the other bucket short.
        self.ensure_bucket(now, peer, dimension)?;
        self.ensure_prefix_bucket(now, peer.aggregate(), dimension)?;

        let peer_ready = {
            let bucket = self.buckets.get_mut(&peer).expect("bucket just ensured");
            bucket.last_touched = now;
            bucket.bucket_mut(dimension).peek(now, peer_config)
        };
        let prefix_ready = {
            let bucket = self
                .prefix_buckets
                .get_mut(&peer.aggregate())
                .expect("prefix bucket just ensured");
            bucket.last_touched = now;
            bucket.bucket_mut(dimension).peek(now, prefix_config)
        };

        if peer_ready && prefix_ready {
            self.buckets
                .get_mut(&peer)
                .expect("bucket just ensured")
                .bucket_mut(dimension)
                .spend();
            self.prefix_buckets
                .get_mut(&peer.aggregate())
                .expect("prefix bucket just ensured")
                .bucket_mut(dimension)
                .spend();
            return Ok(());
        }

        self.bump_counter(dimension);
        if !prefix_ready {
            self.rate_limited_by_prefix_count = self.rate_limited_by_prefix_count.saturating_add(1);
            return Err(format!(
                "E_RATE_LIMITED: {} rate limit reached for the peer's network prefix",
                dimension.error_label()
            ));
        }
        Err(format!(
            "E_RATE_LIMITED: {} rate limit reached",
            dimension.error_label()
        ))
    }

    fn ensure_bucket(
        &mut self,
        now: Instant,
        peer: PeerKey,
        dimension: RateLimitDimension,
    ) -> Result<&mut PeerBucket, String> {
        if !self.buckets.contains_key(&peer)
            && !Self::make_room(
                &mut self.buckets,
                now,
                self.idle_ttl,
                self.max_buckets,
                #[cfg(test)]
                &mut self.eviction_visits,
            )
        {
            self.bump_counter(dimension);
            return Err("E_RATE_LIMITED: peer rate limit bucket capacity reached".to_string());
        }
        Ok(self
            .buckets
            .entry(peer)
            .or_insert_with(|| PeerBucket::new(now, &self.rate_limits)))
    }

    /// Same admission rule as [`Self::ensure_bucket`], against the aggregate
    /// map. Capped separately so the two maps together stay within twice the
    /// per-IP bound rather than growing without limit.
    fn ensure_prefix_bucket(
        &mut self,
        now: Instant,
        prefix: PrefixKey,
        dimension: RateLimitDimension,
    ) -> Result<(), String> {
        if !self.prefix_buckets.contains_key(&prefix)
            && !Self::make_room(
                &mut self.prefix_buckets,
                now,
                self.idle_ttl,
                self.max_buckets,
                #[cfg(test)]
                &mut self.eviction_visits,
            )
        {
            self.bump_counter(dimension);
            self.rate_limited_by_prefix_count = self.rate_limited_by_prefix_count.saturating_add(1);
            return Err(
                "E_RATE_LIMITED: peer prefix rate limit bucket capacity reached".to_string(),
            );
        }
        self.prefix_buckets
            .entry(prefix)
            .or_insert_with(|| PeerBucket::new_aggregate(now, &self.rate_limits));
        Ok(())
    }

    fn decrement_owner(&mut self, peer: PeerKey, now: Instant) {
        if let Some(bucket) = self.buckets.get_mut(&peer) {
            bucket.owner_count = bucket.owner_count.saturating_sub(1);
            bucket.last_touched = now;
        }
        if let Some(bucket) = self.prefix_buckets.get_mut(&peer.aggregate()) {
            bucket.owner_count = bucket.owner_count.saturating_sub(1);
            bucket.last_touched = now;
        }
    }

    /// Make space for one new entry. Below the cap this does nothing (the hot
    /// path never scans). At the cap one pass drops every idle zero-owner
    /// entry and, if the table is still full, the least recently used
    /// zero-owner entry. Owned entries are never evicted, and they number at
    /// most `maxSessions`, below the cap, so a victim exists unless the table
    /// is genuinely all owned. Returns whether an insert now fits.
    fn make_room<K: Copy + Eq + std::hash::Hash>(
        map: &mut HashMap<K, PeerBucket>,
        now: Instant,
        idle_ttl: Duration,
        cap: usize,
        #[cfg(test)] visits: &mut usize,
    ) -> bool {
        if map.len() < cap {
            return true;
        }
        #[cfg(test)]
        {
            *visits += map.len();
        }
        let mut lru: Option<(K, Instant)> = None;
        map.retain(|key, bucket| {
            if bucket.owner_count > 0 {
                return true;
            }
            let idle = now
                .checked_duration_since(bucket.last_touched)
                .unwrap_or_default();
            if idle >= idle_ttl {
                return false;
            }
            if lru.is_none_or(|(_, oldest)| bucket.last_touched < oldest) {
                lru = Some((*key, bucket.last_touched));
            }
            true
        });
        if map.len() < cap {
            return true;
        }
        match lru {
            Some((key, _)) => {
                map.remove(&key);
                true
            }
            None => false,
        }
    }

    fn bump_counter(&mut self, dimension: RateLimitDimension) {
        match dimension {
            RateLimitDimension::Handshake => {
                self.rate_limited_handshake_count =
                    self.rate_limited_handshake_count.saturating_add(1);
            }
            RateLimitDimension::StreamOpen => {
                self.rate_limited_stream_open_count =
                    self.rate_limited_stream_open_count.saturating_add(1);
            }
            RateLimitDimension::DatagramIngress => {
                self.rate_limited_datagram_ingress_count =
                    self.rate_limited_datagram_ingress_count.saturating_add(1);
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StreamKind {
    Bidi,
    Uni,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct GovernorSnapshot {
    pub sessions_active: usize,
    pub handshakes_in_flight: usize,
    pub streams_active_global: usize,
    pub queued_bytes_global: usize,
    pub queued_bytes_for_stream: usize,
    pub host_tokens_active: usize,
    /// Admissions refused at a handshake, session or stream cap (native's
    /// `limitExceededCount`).
    pub limit_exceeded_count: u64,
    /// Inbound datagrams dropped because they did not fit the queued-byte
    /// budget or the event queue, or were larger than `maxDatagramSize` (the
    /// connection stays up).
    pub datagrams_dropped_count: u64,
    /// The share of `datagrams_dropped_count` larger than `maxDatagramSize`
    /// (native's `datagramsDroppedTooLarge`).
    pub datagrams_dropped_too_large_count: u64,
}

#[derive(Clone)]
pub struct Governor {
    inner: Rc<RefCell<GovernorInner>>,
}

pub struct Reservation {
    inner: Option<Rc<RefCell<GovernorInner>>>,
    kind: Option<ReservationKind>,
}

#[derive(Clone, Debug)]
struct HostToken {
    kind: ReservationKind,
}

#[derive(Clone, Debug)]
enum ReservationKind {
    Handshake,
    Session {
        conn: u32,
    },
    Stream {
        conn: u32,
        session_id: u64,
        kind: StreamKind,
    },
    QueuedBytes {
        conn: u32,
        session_id: u64,
        stream: Option<u32>,
        bytes: usize,
    },
}

#[derive(Debug)]
struct GovernorInner {
    limits: WasmLimits,
    sessions_active: usize,
    handshakes_in_flight: usize,
    streams_active_global: usize,
    /// Keyed by (connection, WebTransport session id), like the byte budget:
    /// each session has its own stream caps, as on native.
    streams_bidi_per_session: HashMap<(u32, u64), usize>,
    streams_uni_per_session: HashMap<(u32, u64), usize>,
    queued_bytes_global: usize,
    /// Keyed by (connection, WebTransport session id): like native, each
    /// session has its own `maxQueuedBytesPerSession`, so sibling sessions on
    /// one connection never share a budget.
    queued_bytes_per_session: HashMap<(u32, u64), usize>,
    queued_bytes_per_stream: HashMap<(u32, u32), usize>,
    next_host_token: u32,
    host_token_ceiling: u32,
    host_tokens: HashMap<u32, HostToken>,
    limit_exceeded_count: u64,
    datagrams_dropped_count: u64,
    datagrams_dropped_too_large_count: u64,
}

impl Governor {
    pub fn new(limits: WasmLimits) -> Result<Self, String> {
        limits.validate()?;
        Ok(Self {
            inner: Rc::new(RefCell::new(GovernorInner {
                limits,
                sessions_active: 0,
                handshakes_in_flight: 0,
                streams_active_global: 0,
                streams_bidi_per_session: HashMap::new(),
                streams_uni_per_session: HashMap::new(),
                queued_bytes_global: 0,
                queued_bytes_per_session: HashMap::new(),
                queued_bytes_per_stream: HashMap::new(),
                next_host_token: 1,
                host_token_ceiling: u32::MAX,
                host_tokens: HashMap::new(),
                limit_exceeded_count: 0,
                datagrams_dropped_count: 0,
                datagrams_dropped_too_large_count: 0,
            })),
        })
    }

    pub fn limits(&self) -> WasmLimits {
        self.inner.borrow().limits.clone()
    }

    pub fn reserve_handshake(&self) -> Result<Reservation, Cow<'static, str>> {
        let mut inner = self.inner.borrow_mut();
        if inner.handshakes_in_flight >= inner.limits.max_handshakes_in_flight {
            inner.count_limit_exceeded();
            return Err("E_LIMIT_EXCEEDED: maxHandshakesInFlight reached".into());
        }
        inner.handshakes_in_flight += 1;
        Ok(Reservation::new(
            self.inner.clone(),
            ReservationKind::Handshake,
        ))
    }

    pub fn reserve_session(&self, conn: u32) -> Result<Reservation, Cow<'static, str>> {
        let mut inner = self.inner.borrow_mut();
        if inner.sessions_active >= inner.limits.max_sessions {
            inner.count_limit_exceeded();
            return Err("E_LIMIT_EXCEEDED: maxSessions reached".into());
        }
        inner.sessions_active += 1;
        Ok(Reservation::new(
            self.inner.clone(),
            ReservationKind::Session { conn },
        ))
    }

    /// Admit one stream of WebTransport session `session_id` on `conn`,
    /// whichever side opened it, against the session's cap for its type and
    /// `maxStreamsGlobal`.
    pub fn reserve_stream(
        &self,
        conn: u32,
        session_id: u64,
        kind: StreamKind,
    ) -> Result<Reservation, Cow<'static, str>> {
        self.reserve_stream_counting(conn, session_id, kind, true)
    }

    /// [`reserve_stream`](Self::reserve_stream) for a local open that already
    /// counted its refusal and is trying again while it waits for a slot: a
    /// refusal here is not counted a second time.
    pub fn retry_reserve_stream(
        &self,
        conn: u32,
        session_id: u64,
        kind: StreamKind,
    ) -> Result<Reservation, Cow<'static, str>> {
        self.reserve_stream_counting(conn, session_id, kind, false)
    }

    fn reserve_stream_counting(
        &self,
        conn: u32,
        session_id: u64,
        kind: StreamKind,
        count_refusal: bool,
    ) -> Result<Reservation, Cow<'static, str>> {
        let mut inner = self.inner.borrow_mut();
        if inner.streams_active_global >= inner.limits.max_streams_global {
            if count_refusal {
                inner.count_limit_exceeded();
            }
            return Err("E_LIMIT_EXCEEDED: maxStreamsGlobal reached".into());
        }
        let per_session_limit = match kind {
            StreamKind::Bidi => inner.limits.max_streams_per_session_bidi,
            StreamKind::Uni => inner.limits.max_streams_per_session_uni,
        };
        let map = match kind {
            StreamKind::Bidi => &mut inner.streams_bidi_per_session,
            StreamKind::Uni => &mut inner.streams_uni_per_session,
        };
        let per_session = map.get(&(conn, session_id)).copied().unwrap_or(0);
        if per_session >= per_session_limit {
            let name = match kind {
                StreamKind::Bidi => "maxStreamsPerSessionBidi",
                StreamKind::Uni => "maxStreamsPerSessionUni",
            };
            if count_refusal {
                inner.count_limit_exceeded();
            }
            return Err(format!("E_LIMIT_EXCEEDED: {name} reached").into());
        }
        map.insert((conn, session_id), per_session + 1);
        inner.streams_active_global += 1;
        Ok(Reservation::new(
            self.inner.clone(),
            ReservationKind::Stream {
                conn,
                session_id,
                kind,
            },
        ))
    }

    /// Charge `bytes` of one inbound event of WebTransport session
    /// `session_id` on `conn` (and of `stream`, for stream data) against the
    /// stream, session and global budgets.
    pub fn reserve_event_bytes(
        &self,
        conn: u32,
        session_id: u64,
        stream: Option<u32>,
        bytes: usize,
    ) -> Result<Reservation, Cow<'static, str>> {
        let mut inner = self.inner.borrow_mut();
        let next_global = inner
            .queued_bytes_global
            .checked_add(bytes)
            .ok_or(Cow::Borrowed("E_QUEUE_FULL: queued byte counter overflow"))?;
        if next_global > inner.limits.max_queued_bytes_global {
            return Err("E_QUEUE_FULL: maxQueuedBytesGlobal reached".into());
        }
        let session_current = inner
            .queued_bytes_per_session
            .get(&(conn, session_id))
            .copied()
            .unwrap_or(0);
        let next_session = session_current.checked_add(bytes).ok_or(Cow::Borrowed(
            "E_QUEUE_FULL: session queued byte counter overflow",
        ))?;
        if next_session > inner.limits.max_queued_bytes_per_session {
            return Err("E_QUEUE_FULL: maxQueuedBytesPerSession reached".into());
        }
        if let Some(stream_id) = stream {
            let key = (conn, stream_id);
            let stream_current = inner
                .queued_bytes_per_stream
                .get(&key)
                .copied()
                .unwrap_or(0);
            let next_stream = stream_current.checked_add(bytes).ok_or(Cow::Borrowed(
                "E_QUEUE_FULL: stream queued byte counter overflow",
            ))?;
            if next_stream > inner.limits.max_queued_bytes_per_stream {
                return Err("E_QUEUE_FULL: maxQueuedBytesPerStream reached".into());
            }
            inner.queued_bytes_per_stream.insert(key, next_stream);
        }
        inner.queued_bytes_global = next_global;
        inner
            .queued_bytes_per_session
            .insert((conn, session_id), next_session);
        Ok(Reservation::new(
            self.inner.clone(),
            ReservationKind::QueuedBytes {
                conn,
                session_id,
                stream,
                bytes,
            },
        ))
    }

    /// Remaining reliable-event capacity for one session/stream. Callers
    /// use this before consuming QUIC stream bytes so a full host queue applies
    /// backpressure instead of forcing `reserve_event_bytes` to drop data.
    pub fn available_event_bytes(&self, conn: u32, session_id: u64, stream: Option<u32>) -> usize {
        let inner = self.inner.borrow();
        let global = inner
            .limits
            .max_queued_bytes_global
            .saturating_sub(inner.queued_bytes_global);
        let session = inner.limits.max_queued_bytes_per_session.saturating_sub(
            inner
                .queued_bytes_per_session
                .get(&(conn, session_id))
                .copied()
                .unwrap_or(0),
        );
        let stream = stream.map_or(usize::MAX, |stream| {
            inner.limits.max_queued_bytes_per_stream.saturating_sub(
                inner
                    .queued_bytes_per_stream
                    .get(&(conn, stream))
                    .copied()
                    .unwrap_or(0),
            )
        });
        global.min(session).min(stream)
    }

    /// Remaining global capacity: what is left for an event whose session is
    /// not known until it has been read (an inbound QUIC datagram).
    pub fn available_global_event_bytes(&self) -> usize {
        let inner = self.inner.borrow();
        inner
            .limits
            .max_queued_bytes_global
            .saturating_sub(inner.queued_bytes_global)
    }

    /// Bytes currently charged to one WebTransport session.
    pub fn session_queued_bytes(&self, conn: u32, session_id: u64) -> usize {
        self.inner
            .borrow()
            .queued_bytes_per_session
            .get(&(conn, session_id))
            .copied()
            .unwrap_or(0)
    }

    pub fn transfer_to_host(&self, mut reservation: Reservation) -> Result<u32, String> {
        let Some(kind) = reservation.kind.take() else {
            return Err("E_INTERNAL: reservation already consumed".to_string());
        };
        let Some(inner_rc) = reservation.inner.take() else {
            return Err("E_INTERNAL: reservation missing governor".to_string());
        };
        match kind {
            ReservationKind::QueuedBytes { .. } => {
                let mut inner = inner_rc.borrow_mut();
                let token = match Self::allocate_host_token(&mut inner) {
                    Ok(token) => token,
                    Err(error) => {
                        GovernorInner::release_kind(&mut inner, &kind);
                        return Err(error);
                    }
                };
                inner.host_tokens.insert(token, HostToken { kind });
                Ok(token)
            }
            other => {
                drop(Reservation {
                    inner: Some(inner_rc),
                    kind: Some(other),
                });
                Err("E_INTERNAL: only queued-byte reservations can transfer to host".to_string())
            }
        }
    }

    pub fn release_host_token(&self, token: u32) -> bool {
        self.release_host_token_with_context(token).is_some()
    }

    /// Release a host token and return the queue it freed so the endpoint can
    /// resume any reliable streams parked behind that capacity.
    pub(crate) fn release_host_token_with_context(&self, token: u32) -> Option<(u32, Option<u32>)> {
        let host = self.inner.borrow_mut().host_tokens.remove(&token)?;
        let context = match &host.kind {
            ReservationKind::QueuedBytes { conn, stream, .. } => Some((*conn, *stream)),
            _ => None,
        };
        GovernorInner::release_kind(&mut self.inner.borrow_mut(), &host.kind);
        context
    }

    /// Release every payload reservation currently owned by the JS host.
    /// Endpoint teardown uses this as a last-resort safety net after the host
    /// has released its individual leases. Returning the count makes repeated
    /// close/churn behavior directly verifiable.
    pub fn release_all_host_tokens(&self) -> usize {
        let mut inner = self.inner.borrow_mut();
        let hosts = std::mem::take(&mut inner.host_tokens);
        let count = hosts.len();
        for host in hosts.values() {
            GovernorInner::release_kind(&mut inner, &host.kind);
        }
        count
    }

    fn allocate_host_token(inner: &mut GovernorInner) -> Result<u32, String> {
        let ceiling = inner.host_token_ceiling.max(1);
        let start = inner.next_host_token.clamp(1, ceiling);
        let mut candidate = start;
        loop {
            if !inner.host_tokens.contains_key(&candidate) {
                inner.next_host_token = if candidate >= ceiling {
                    1
                } else {
                    candidate + 1
                };
                return Ok(candidate);
            }
            candidate = if candidate >= ceiling {
                1
            } else {
                candidate + 1
            };
            if candidate == start {
                return Err("E_LIMIT_EXCEEDED: host reservation token space exhausted".to_string());
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn set_host_token_ceiling_for_test(&self, ceiling: u32) {
        let mut inner = self.inner.borrow_mut();
        inner.host_token_ceiling = ceiling.max(1);
        inner.next_host_token = inner.next_host_token.clamp(1, inner.host_token_ceiling);
    }

    pub fn snapshot(&self, conn: u32, stream: Option<u32>) -> GovernorSnapshot {
        let inner = self.inner.borrow();
        GovernorSnapshot {
            sessions_active: inner.sessions_active,
            handshakes_in_flight: inner.handshakes_in_flight,
            streams_active_global: inner.streams_active_global,
            queued_bytes_global: inner.queued_bytes_global,
            queued_bytes_for_stream: stream
                .and_then(|stream_id| {
                    inner
                        .queued_bytes_per_stream
                        .get(&(conn, stream_id))
                        .copied()
                })
                .unwrap_or(0),
            host_tokens_active: inner.host_tokens.len(),
            limit_exceeded_count: inner.limit_exceeded_count,
            datagrams_dropped_count: inner.datagrams_dropped_count,
            datagrams_dropped_too_large_count: inner.datagrams_dropped_too_large_count,
        }
    }

    /// Count one inbound datagram dropped for lack of queue budget.
    pub fn count_datagram_dropped(&self) {
        let mut inner = self.inner.borrow_mut();
        inner.datagrams_dropped_count = inner.datagrams_dropped_count.saturating_add(1);
    }

    /// Count one inbound datagram dropped for being larger than
    /// `maxDatagramSize`; it is one of the dropped datagrams too.
    pub fn count_datagram_dropped_too_large(&self) {
        let mut inner = self.inner.borrow_mut();
        inner.datagrams_dropped_count = inner.datagrams_dropped_count.saturating_add(1);
        inner.datagrams_dropped_too_large_count =
            inner.datagrams_dropped_too_large_count.saturating_add(1);
    }
}

impl GovernorInner {
    fn count_limit_exceeded(&mut self) {
        self.limit_exceeded_count = self.limit_exceeded_count.saturating_add(1);
    }

    fn release_kind(&mut self, kind: &ReservationKind) {
        match kind {
            ReservationKind::Handshake => {
                self.handshakes_in_flight = self.handshakes_in_flight.saturating_sub(1);
            }
            ReservationKind::Session { conn } => {
                let _ = conn;
                self.sessions_active = self.sessions_active.saturating_sub(1);
            }
            ReservationKind::Stream {
                conn,
                session_id,
                kind,
            } => {
                self.streams_active_global = self.streams_active_global.saturating_sub(1);
                let map = match kind {
                    StreamKind::Bidi => &mut self.streams_bidi_per_session,
                    StreamKind::Uni => &mut self.streams_uni_per_session,
                };
                Self::decrement_map(map, (*conn, *session_id));
            }
            ReservationKind::QueuedBytes {
                conn,
                session_id,
                stream,
                bytes,
            } => {
                self.queued_bytes_global = self.queued_bytes_global.saturating_sub(*bytes);
                Self::decrement_bytes_map(
                    &mut self.queued_bytes_per_session,
                    (*conn, *session_id),
                    *bytes,
                );
                if let Some(stream_id) = stream {
                    Self::decrement_bytes_map(
                        &mut self.queued_bytes_per_stream,
                        (*conn, *stream_id),
                        *bytes,
                    );
                }
            }
        }
    }

    fn decrement_map(map: &mut HashMap<(u32, u64), usize>, key: (u32, u64)) {
        if let Some(value) = map.get_mut(&key) {
            if *value <= 1 {
                map.remove(&key);
            } else {
                *value -= 1;
            }
        }
    }

    fn decrement_bytes_map<K: Eq + std::hash::Hash + Copy>(
        map: &mut HashMap<K, usize>,
        key: K,
        bytes: usize,
    ) {
        if let Some(value) = map.get_mut(&key) {
            if *value <= bytes {
                map.remove(&key);
            } else {
                *value -= bytes;
            }
        }
    }
}

impl Reservation {
    fn new(inner: Rc<RefCell<GovernorInner>>, kind: ReservationKind) -> Self {
        Self {
            inner: Some(inner),
            kind: Some(kind),
        }
    }

    #[cfg(test)]
    fn clear_kind_for_test(&mut self) {
        self.kind = None;
    }

    #[cfg(test)]
    fn clear_inner_for_test(&mut self) {
        self.inner = None;
    }
}

impl Drop for Reservation {
    fn drop(&mut self) {
        let Some(inner) = self.inner.take() else {
            return;
        };
        let Some(kind) = self.kind.take() else {
            return;
        };
        GovernorInner::release_kind(&mut inner.borrow_mut(), &kind);
    }
}

#[cfg(test)]
mod tests {
    use std::net::{IpAddr, Ipv4Addr, SocketAddr};
    use std::time::Duration;

    use web_time::Instant;

    use super::{
        Governor, PeerKey, PeerRateLimiter, RateLimitDimension, StreamKind, WasmLimits,
        WasmRateLimits, AGGREGATE_RATE_MULTIPLIER,
    };

    #[test]
    fn defaults_match_authoritative_v1_limits() {
        let limits = WasmLimits::default();
        assert_eq!(limits.max_sessions, 2000);
        assert_eq!(limits.max_handshakes_in_flight, 200);
        assert_eq!(limits.max_streams_per_session_bidi, 200);
        assert_eq!(limits.max_streams_per_session_uni, 200);
        assert_eq!(limits.max_streams_global, 50_000);
        assert_eq!(limits.max_datagram_size, 1200);
        assert_eq!(limits.max_queued_bytes_global, 512 * 1024 * 1024);
        assert_eq!(limits.max_queued_bytes_per_session, 2 * 1024 * 1024);
        assert_eq!(limits.max_queued_bytes_per_stream, 256 * 1024);
        assert_eq!(limits.backpressure_timeout_ms, 5_000);
        assert_eq!(limits.handshake_timeout_ms, 10_000);
        assert_eq!(limits.idle_timeout_ms, 60_000);
    }

    #[test]
    fn rate_limit_defaults_match_authoritative_v1_limits() {
        let limits = WasmRateLimits::default();
        assert_eq!(limits.handshakes_per_sec, 20);
        assert_eq!(limits.handshakes_burst, 40);
        assert_eq!(limits.stream_opens_per_sec, 200);
        assert_eq!(limits.stream_opens_burst, 400);
        assert_eq!(limits.datagrams_ingress_per_sec, 2000);
        assert_eq!(limits.datagrams_ingress_burst, 5000);
    }

    #[test]
    fn rate_limit_validation_rejects_zero_and_burst_below_rate() {
        let limits = WasmRateLimits {
            handshakes_per_sec: 0,
            ..WasmRateLimits::default()
        };
        assert_eq!(
            limits.validate(),
            Err("E_INTERNAL: rateLimits.handshakesPerSec must be a positive integer".to_string())
        );

        let base = WasmRateLimits::default();
        let limits = WasmRateLimits {
            stream_opens_burst: base.stream_opens_per_sec - 1,
            ..base
        };
        assert_eq!(
            limits.validate(),
            Err(
                "E_INTERNAL: rateLimits.streamOpensBurst must be >= rateLimits.streamOpensPerSec"
                    .to_string()
            )
        );
    }

    #[test]
    fn rate_limit_boundary_plus_one_and_refill_are_deterministic() {
        let now = Instant::now();
        let mut limiter = PeerRateLimiter::new(
            WasmRateLimits {
                handshakes_per_sec: 2,
                handshakes_burst: 2,
                stream_opens_per_sec: 1,
                stream_opens_burst: 1,
                datagrams_ingress_per_sec: 1,
                datagrams_ingress_burst: 1,
            },
            &WasmLimits {
                max_sessions: 2,
                max_handshakes_in_flight: 2,
                handshake_timeout_ms: 25,
                idle_timeout_ms: 1000,
                ..WasmLimits::default()
            },
        )
        .expect("rate limiter");
        let peer = SocketAddr::from((Ipv4Addr::new(127, 0, 0, 1), 4433));

        assert!(
            limiter
                .check(now, peer, RateLimitDimension::Handshake)
                .is_ok(),
            "burst item 1 should pass"
        );
        assert!(
            limiter
                .check(now, peer, RateLimitDimension::Handshake)
                .is_ok(),
            "burst item 2 should pass"
        );
        assert_eq!(
            limiter
                .check(now, peer, RateLimitDimension::Handshake)
                .err()
                .as_deref(),
            Some("E_RATE_LIMITED: handshakes rate limit reached")
        );

        assert_eq!(
            limiter
                .check(
                    now + Duration::from_millis(499),
                    peer,
                    RateLimitDimension::Handshake
                )
                .err()
                .as_deref(),
            Some("E_RATE_LIMITED: handshakes rate limit reached")
        );
        assert!(
            limiter
                .check(
                    now + Duration::from_millis(500),
                    peer,
                    RateLimitDimension::Handshake
                )
                .is_ok(),
            "one token should refill after 500ms at 2/s"
        );
    }

    #[test]
    fn rate_limit_normalizes_ip_and_bounds_source_port_churn() {
        let now = Instant::now();
        let mut limiter = PeerRateLimiter::new(
            WasmRateLimits {
                handshakes_per_sec: 1,
                handshakes_burst: 1,
                stream_opens_per_sec: 1,
                stream_opens_burst: 1,
                datagrams_ingress_per_sec: 1,
                datagrams_ingress_burst: 1,
            },
            &WasmLimits {
                max_sessions: 4,
                max_handshakes_in_flight: 2,
                handshake_timeout_ms: 25,
                idle_timeout_ms: 1000,
                ..WasmLimits::default()
            },
        )
        .expect("rate limiter");
        let ipv4_a = SocketAddr::from((Ipv4Addr::new(127, 0, 0, 1), 4000));
        let ipv4_b = SocketAddr::from((Ipv4Addr::new(127, 0, 0, 1), 4999));
        let mapped = SocketAddr::new(
            IpAddr::from("::ffff:127.0.0.1".parse::<std::net::Ipv6Addr>().unwrap()),
            5001,
        );

        assert!(limiter
            .check(now, ipv4_a, RateLimitDimension::Handshake)
            .is_ok());
        assert_eq!(
            limiter
                .check(now, ipv4_b, RateLimitDimension::Handshake)
                .err()
                .as_deref(),
            Some("E_RATE_LIMITED: handshakes rate limit reached"),
            "same IPv4 with another source port must share one bucket"
        );
        assert_eq!(
            limiter
                .check(now, mapped, RateLimitDimension::Handshake)
                .err()
                .as_deref(),
            Some("E_RATE_LIMITED: handshakes rate limit reached"),
            "IPv4-mapped IPv6 must normalize to the same bucket"
        );
        assert_eq!(limiter.snapshot().bucket_count, 1);
    }

    #[test]
    fn rate_limit_idle_eviction_cleanup_and_cross_peer_isolation_hold() {
        let now = Instant::now();
        let mut limiter = PeerRateLimiter::new(
            WasmRateLimits {
                handshakes_per_sec: 1,
                handshakes_burst: 1,
                stream_opens_per_sec: 1,
                stream_opens_burst: 1,
                datagrams_ingress_per_sec: 1,
                datagrams_ingress_burst: 1,
            },
            &WasmLimits {
                max_sessions: 1,
                max_handshakes_in_flight: 1,
                handshake_timeout_ms: 10,
                idle_timeout_ms: 25,
                ..WasmLimits::default()
            },
        )
        .expect("rate limiter");
        let peer_a = SocketAddr::from((Ipv4Addr::new(127, 0, 0, 1), 4000));
        let peer_b = SocketAddr::from((Ipv4Addr::new(127, 0, 0, 2), 4000));

        assert!(limiter
            .check(now, peer_a, RateLimitDimension::Handshake)
            .is_ok());
        limiter
            .attach_connection(10, peer_a, now)
            .expect("attach connection A");
        assert!(
            limiter
                .check(now, peer_b, RateLimitDimension::Handshake)
                .is_ok(),
            "peer B must remain isolated from peer A exhaustion"
        );
        limiter
            .attach_connection(20, peer_b, now)
            .expect("attach connection B");

        limiter.release_connection(10, now + Duration::from_millis(1));
        limiter.release_connection(20, now + Duration::from_millis(1));
        assert_eq!(limiter.snapshot().bucket_count, 2);

        assert!(
            limiter
                .check(
                    now + Duration::from_millis(30),
                    SocketAddr::from((Ipv4Addr::new(127, 0, 0, 3), 4000)),
                    RateLimitDimension::Handshake
                )
                .is_ok(),
            "a new peer is admitted below capacity"
        );
        // Idle zero-owner buckets are reclaimed only when the table is full
        // (see the full_bucket_table_* tests), never on a below-cap check.
        assert_eq!(limiter.snapshot().bucket_count, 3);

        limiter.clear();
        assert_eq!(limiter.snapshot().bucket_count, 0);
    }

    #[test]
    fn rate_limit_unknown_connection_fails_closed_and_cleanup_removes_ownership() {
        let now = Instant::now();
        let mut limiter = PeerRateLimiter::new(
            WasmRateLimits {
                handshakes_per_sec: 1,
                handshakes_burst: 1,
                stream_opens_per_sec: 1,
                stream_opens_burst: 1,
                datagrams_ingress_per_sec: 1,
                datagrams_ingress_burst: 1,
            },
            &WasmLimits {
                max_sessions: 2,
                max_handshakes_in_flight: 2,
                handshake_timeout_ms: 10,
                idle_timeout_ms: 25,
                ..WasmLimits::default()
            },
        )
        .expect("rate limiter");
        let peer = SocketAddr::from((Ipv4Addr::new(127, 0, 0, 1), 4000));

        limiter
            .attach_connection(10, peer, now)
            .expect("attach connection");
        assert!(limiter
            .check_connection(now, 10, RateLimitDimension::StreamOpen)
            .is_ok());

        limiter.release_connection(10, now + Duration::from_millis(1));
        assert_eq!(
            limiter
                .check_connection(
                    now + Duration::from_millis(2),
                    10,
                    RateLimitDimension::DatagramIngress
                )
                .err()
                .as_deref(),
            Some("E_INTERNAL: missing peer ownership for datagramsIngress rate limiting")
        );

        limiter.clear();
        assert_eq!(limiter.snapshot().bucket_count, 0);
        assert_eq!(
            limiter
                .check_connection(
                    now + Duration::from_millis(3),
                    10,
                    RateLimitDimension::StreamOpen
                )
                .err()
                .as_deref(),
            Some("E_INTERNAL: missing peer ownership for streamOpens rate limiting")
        );
    }

    #[test]
    fn exact_limit_and_limit_plus_one_reservations_are_enforced_and_released() {
        let governor = Governor::new(WasmLimits {
            max_sessions: 1,
            max_handshakes_in_flight: 1,
            max_streams_per_session_bidi: 1,
            max_streams_per_session_uni: 1,
            max_streams_global: 1,
            max_datagram_size: 8,
            max_queued_bytes_global: 8,
            max_queued_bytes_per_session: 8,
            max_queued_bytes_per_stream: 8,
            backpressure_timeout_ms: 5,
            handshake_timeout_ms: 7,
            idle_timeout_ms: 11,
        })
        .expect("governor");

        let handshake = governor.reserve_handshake().expect("limit");
        assert!(
            governor.reserve_handshake().is_err(),
            "limit+1 handshake must fail"
        );

        let session = governor.reserve_session(1).expect("session");
        assert!(
            governor.reserve_session(2).is_err(),
            "limit+1 session must fail"
        );

        let stream = governor
            .reserve_stream(1, 0, StreamKind::Bidi)
            .expect("stream");
        assert!(
            governor.reserve_stream(1, 0, StreamKind::Bidi).is_err(),
            "limit+1 stream must fail"
        );

        let bytes = governor
            .reserve_event_bytes(1, 0, Some(1), 8)
            .expect("queued bytes at limit");
        assert!(
            governor.reserve_event_bytes(1, 0, Some(1), 1).is_err(),
            "limit+1 queued bytes must fail"
        );

        drop(bytes);
        drop(stream);
        drop(session);
        drop(handshake);

        let snapshot = governor.snapshot(1, Some(1));
        assert_eq!(snapshot.handshakes_in_flight, 0);
        assert_eq!(snapshot.sessions_active, 0);
        assert_eq!(snapshot.streams_active_global, 0);
        assert_eq!(snapshot.queued_bytes_global, 0);
    }

    #[test]
    fn host_transfer_keeps_bytes_reserved_until_released_once() {
        let governor = Governor::new(WasmLimits {
            max_queued_bytes_global: 64,
            max_queued_bytes_per_session: 64,
            max_queued_bytes_per_stream: 64,
            ..WasmLimits::default()
        })
        .expect("governor");

        let reservation = governor
            .reserve_event_bytes(9, 0, Some(4), 32)
            .expect("queued");
        let token = governor.transfer_to_host(reservation).expect("token");
        assert!(token > 0, "host transfer must mint an opaque token");

        let snapshot = governor.snapshot(9, Some(4));
        assert_eq!(snapshot.queued_bytes_global, 32);
        assert_eq!(snapshot.host_tokens_active, 1);

        assert!(governor.release_host_token(token), "first release works");
        assert!(
            !governor.release_host_token(token),
            "second release is idempotent and must report false"
        );

        let snapshot = governor.snapshot(9, Some(4));
        assert_eq!(snapshot.queued_bytes_global, 0);
        assert_eq!(snapshot.host_tokens_active, 0);
    }

    #[test]
    fn bidi_uni_and_global_stream_limits_are_counted_independently() {
        let governor = Governor::new(WasmLimits {
            max_sessions: 4,
            max_handshakes_in_flight: 4,
            max_streams_per_session_bidi: 1,
            max_streams_per_session_uni: 1,
            max_streams_global: 2,
            max_datagram_size: 8,
            max_queued_bytes_global: 64,
            max_queued_bytes_per_session: 64,
            max_queued_bytes_per_stream: 64,
            backpressure_timeout_ms: 5,
            handshake_timeout_ms: 7,
            idle_timeout_ms: 11,
        })
        .expect("governor");

        let bidi = governor
            .reserve_stream(7, 0, StreamKind::Bidi)
            .expect("first bidi within limit");
        assert!(
            governor.reserve_stream(7, 0, StreamKind::Bidi).is_err(),
            "second bidi on same session must trip maxStreamsPerSessionBidi"
        );

        let uni = governor
            .reserve_stream(7, 0, StreamKind::Uni)
            .expect("first uni within limit");
        assert!(
            governor.reserve_stream(7, 0, StreamKind::Uni).is_err(),
            "second uni on same session must trip maxStreamsPerSessionUni"
        );
        assert!(
            governor.reserve_stream(8, 0, StreamKind::Bidi).is_err(),
            "third concurrent stream must trip maxStreamsGlobal"
        );

        drop(uni);
        drop(bidi);

        let snapshot = governor.snapshot(7, Some(10));
        assert_eq!(snapshot.streams_active_global, 0);
    }

    #[test]
    fn queued_byte_limits_enforce_stream_then_session_then_global_boundaries() {
        let governor = Governor::new(WasmLimits {
            max_sessions: 4,
            max_handshakes_in_flight: 4,
            max_streams_per_session_bidi: 4,
            max_streams_per_session_uni: 4,
            max_streams_global: 8,
            max_datagram_size: 8,
            max_queued_bytes_global: 10,
            max_queued_bytes_per_session: 6,
            max_queued_bytes_per_stream: 4,
            backpressure_timeout_ms: 5,
            handshake_timeout_ms: 7,
            idle_timeout_ms: 11,
        })
        .expect("governor");

        let stream_full = governor
            .reserve_event_bytes(1, 0, Some(1), 4)
            .expect("stream bytes at exact limit");
        assert!(
            governor.reserve_event_bytes(1, 0, Some(1), 1).is_err(),
            "limit+1 on one stream must trip maxQueuedBytesPerStream"
        );

        let session_full = governor
            .reserve_event_bytes(1, 0, Some(2), 2)
            .expect("session bytes at exact limit");
        assert!(
            governor.reserve_event_bytes(1, 0, Some(3), 1).is_err(),
            "limit+1 on one session must trip maxQueuedBytesPerSession"
        );

        let global_full = governor
            .reserve_event_bytes(2, 0, Some(1), 4)
            .expect("global bytes at exact limit");
        assert!(
            governor.reserve_event_bytes(3, 0, Some(1), 1).is_err(),
            "limit+1 across sessions must trip maxQueuedBytesGlobal"
        );

        drop(global_full);
        drop(session_full);
        drop(stream_full);

        let snapshot_a = governor.snapshot(1, Some(1));
        let snapshot_b = governor.snapshot(2, Some(1));
        assert_eq!(snapshot_a.queued_bytes_global, 0);
        assert_eq!(governor.session_queued_bytes(1, 0), 0);
        assert_eq!(snapshot_a.queued_bytes_for_stream, 0);
        assert_eq!(snapshot_b.queued_bytes_global, 0);
        assert_eq!(governor.session_queued_bytes(2, 0), 0);
        assert_eq!(snapshot_b.queued_bytes_for_stream, 0);
    }

    #[test]
    fn accounted_zero_byte_event_reservations_charge_one_logical_byte_and_recover() {
        let governor = Governor::new(WasmLimits {
            max_queued_bytes_global: 2,
            max_queued_bytes_per_session: 2,
            max_queued_bytes_per_stream: 2,
            ..WasmLimits::default()
        })
        .expect("governor");

        let first = governor
            .reserve_event_bytes(1, 0, None, 1)
            .expect("first zero-byte datagram");
        let second = governor
            .reserve_event_bytes(1, 0, Some(7), 1)
            .expect("second zero-byte stream item");
        assert_eq!(
            governor
                .reserve_event_bytes(1, 0, Some(8), 1)
                .err()
                .expect("limit+1 zero-byte reservation"),
            "E_QUEUE_FULL: maxQueuedBytesGlobal reached"
        );

        let snapshot = governor.snapshot(1, Some(7));
        assert_eq!(snapshot.queued_bytes_global, 2);
        assert_eq!(governor.session_queued_bytes(1, 0), 2);
        assert_eq!(snapshot.queued_bytes_for_stream, 1);

        drop(second);
        drop(first);
        assert_eq!(
            governor.snapshot(1, Some(7)),
            super::GovernorSnapshot::default()
        );
    }

    #[test]
    fn every_count_limit_accepts_exact_boundary_rejects_limit_plus_one_and_recovers() {
        let governor = Governor::new(WasmLimits {
            max_sessions: 2,
            max_handshakes_in_flight: 2,
            max_streams_per_session_bidi: 2,
            max_streams_per_session_uni: 2,
            max_streams_global: 4,
            ..WasmLimits::default()
        })
        .expect("governor");

        for round in 1..=32u64 {
            let handshakes = [
                governor.reserve_handshake().expect("handshake 1"),
                governor
                    .reserve_handshake()
                    .expect("handshake 2 exact limit"),
            ];
            assert_eq!(
                governor.reserve_handshake().err().expect("limit+1 error"),
                "E_LIMIT_EXCEEDED: maxHandshakesInFlight reached"
            );

            let sessions = [
                governor.reserve_session(1).expect("session 1"),
                governor.reserve_session(2).expect("session 2 exact limit"),
            ];
            assert_eq!(
                governor.reserve_session(3).err().expect("limit+1 error"),
                "E_LIMIT_EXCEEDED: maxSessions reached"
            );

            let streams = [
                governor
                    .reserve_stream(1, 0, StreamKind::Bidi)
                    .expect("bidi 1"),
                governor
                    .reserve_stream(1, 0, StreamKind::Bidi)
                    .expect("bidi 2 exact session limit"),
                governor
                    .reserve_stream(2, 0, StreamKind::Uni)
                    .expect("uni 1"),
                governor
                    .reserve_stream(2, 0, StreamKind::Uni)
                    .expect("uni 2 exact global limit"),
            ];
            assert_eq!(
                governor
                    .reserve_stream(1, 0, StreamKind::Bidi)
                    .err()
                    .expect("limit+1 error"),
                "E_LIMIT_EXCEEDED: maxStreamsGlobal reached"
            );

            drop(streams);
            let bidi = [
                governor
                    .reserve_stream(1, 0, StreamKind::Bidi)
                    .expect("bidi 1 after recovery"),
                governor
                    .reserve_stream(1, 0, StreamKind::Bidi)
                    .expect("bidi 2 exact per-session limit"),
            ];
            assert_eq!(
                governor
                    .reserve_stream(1, 0, StreamKind::Bidi)
                    .err()
                    .expect("limit+1 error"),
                "E_LIMIT_EXCEEDED: maxStreamsPerSessionBidi reached"
            );
            drop(bidi);

            let uni = [
                governor
                    .reserve_stream(1, 0, StreamKind::Uni)
                    .expect("uni 1 after recovery"),
                governor
                    .reserve_stream(1, 0, StreamKind::Uni)
                    .expect("uni 2 exact per-session limit"),
            ];
            assert_eq!(
                governor
                    .reserve_stream(1, 0, StreamKind::Uni)
                    .err()
                    .expect("limit+1 error"),
                "E_LIMIT_EXCEEDED: maxStreamsPerSessionUni reached"
            );

            drop(uni);
            drop(sessions);
            drop(handshakes);
            // Every refusal above is counted once (handshake, session, global
            // stream, per-session bidi, per-session uni); admissions are not.
            assert_eq!(
                governor.snapshot(1, None),
                super::GovernorSnapshot {
                    limit_exceeded_count: 5 * round,
                    ..super::GovernorSnapshot::default()
                }
            );
        }
    }

    #[test]
    fn sessions_on_one_connection_have_their_own_stream_caps_under_the_global_one() {
        let governor = Governor::new(WasmLimits {
            max_streams_per_session_bidi: 2,
            max_streams_per_session_uni: 1,
            max_streams_global: 4,
            ..WasmLimits::default()
        })
        .expect("governor");
        let (conn, a, b) = (1, 0, 4);

        let a_bidi = [
            governor.reserve_stream(conn, a, StreamKind::Bidi).unwrap(),
            governor.reserve_stream(conn, a, StreamKind::Bidi).unwrap(),
        ];
        assert_eq!(
            governor
                .reserve_stream(conn, a, StreamKind::Bidi)
                .err()
                .as_deref(),
            Some("E_LIMIT_EXCEEDED: maxStreamsPerSessionBidi reached")
        );
        // Session B on the same connection is not held back by A's cap.
        let b_uni = governor.reserve_stream(conn, b, StreamKind::Uni).unwrap();
        assert_eq!(
            governor
                .reserve_stream(conn, b, StreamKind::Uni)
                .err()
                .as_deref(),
            Some("E_LIMIT_EXCEEDED: maxStreamsPerSessionUni reached")
        );
        let b_bidi = governor.reserve_stream(conn, b, StreamKind::Bidi).unwrap();
        // Four streams are open: the global cap refuses even a session under
        // its own caps.
        assert_eq!(
            governor
                .reserve_stream(conn, b, StreamKind::Bidi)
                .err()
                .as_deref(),
            Some("E_LIMIT_EXCEEDED: maxStreamsGlobal reached")
        );

        // A released stream gives its session the slot back.
        let [a_first, a_second] = a_bidi;
        drop(a_first);
        let a_again = governor.reserve_stream(conn, a, StreamKind::Bidi).unwrap();
        drop([a_again, a_second, b_bidi, b_uni]);
        assert_eq!(governor.snapshot(conn, None).streams_active_global, 0);
        assert_eq!(governor.snapshot(conn, None).limit_exceeded_count, 3);
        assert!(governor.inner.borrow().streams_bidi_per_session.is_empty());
        assert!(governor.inner.borrow().streams_uni_per_session.is_empty());
    }

    /// A local open waiting for a slot (`waitUntilAvailable`) counts one
    /// refusal, as native does, not one per retry while it waits.
    #[test]
    fn a_retried_stream_reservation_does_not_count_its_refusal_again() {
        let governor = Governor::new(WasmLimits {
            max_streams_per_session_bidi: 1,
            ..WasmLimits::default()
        })
        .unwrap();
        let (conn, session) = (7, 0);
        let held = governor
            .reserve_stream(conn, session, StreamKind::Bidi)
            .unwrap();
        assert!(governor
            .reserve_stream(conn, session, StreamKind::Bidi)
            .is_err());
        for _ in 0..30 {
            assert_eq!(
                governor
                    .retry_reserve_stream(conn, session, StreamKind::Bidi)
                    .err()
                    .as_deref(),
                Some("E_LIMIT_EXCEEDED: maxStreamsPerSessionBidi reached")
            );
        }
        assert_eq!(governor.snapshot(conn, None).limit_exceeded_count, 1);
        drop(held);
        let retried = governor
            .retry_reserve_stream(conn, session, StreamKind::Bidi)
            .expect("a freed slot is taken by the retry");
        drop(retried);
    }

    #[test]
    fn sessions_on_one_connection_have_their_own_byte_budget_under_the_global_one() {
        let governor = Governor::new(WasmLimits {
            max_queued_bytes_global: 12,
            max_queued_bytes_per_session: 8,
            max_queued_bytes_per_stream: 8,
            ..WasmLimits::default()
        })
        .expect("governor");
        let (conn, a, b) = (1, 0, 4);

        let a_full = governor
            .reserve_event_bytes(conn, a, None, 8)
            .expect("session A at its limit");
        assert_eq!(
            governor.reserve_event_bytes(conn, a, Some(1), 1).err(),
            Some("E_QUEUE_FULL: maxQueuedBytesPerSession reached".into())
        );
        assert_eq!(governor.available_event_bytes(conn, a, None), 0);
        assert_eq!(governor.available_event_bytes(conn, b, None), 4);

        // Session B on the same connection is limited only by what is left
        // globally, never by A.
        let b_part = governor
            .reserve_event_bytes(conn, b, Some(5), 4)
            .expect("session B beside a full session A");
        assert_eq!(
            governor.reserve_event_bytes(conn, b, None, 1).err(),
            Some("E_QUEUE_FULL: maxQueuedBytesGlobal reached".into())
        );
        assert_eq!(governor.snapshot(conn, None).queued_bytes_global, 12);
        assert_eq!(governor.session_queued_bytes(conn, a), 8);
        assert_eq!(governor.session_queued_bytes(conn, b), 4);

        // Releasing A leaves B's charge alone and frees A's share for B.
        let token = governor.transfer_to_host(a_full).expect("host token");
        assert!(governor.release_host_token(token));
        assert_eq!(governor.session_queued_bytes(conn, a), 0);
        assert_eq!(governor.session_queued_bytes(conn, b), 4);
        assert_eq!(governor.available_event_bytes(conn, b, None), 4);
        let b_rest = governor
            .reserve_event_bytes(conn, b, None, 4)
            .expect("session B up to its own limit");
        assert_eq!(governor.session_queued_bytes(conn, b), 8);
        drop(b_rest);
        drop(b_part);
        assert_eq!(
            governor.snapshot(conn, Some(5)),
            super::GovernorSnapshot::default()
        );
        assert_eq!(governor.available_global_event_bytes(), 12);
    }

    #[test]
    fn every_byte_limit_has_stable_boundary_error_and_multi_session_isolation() {
        let governor = Governor::new(WasmLimits {
            max_queued_bytes_global: 12,
            max_queued_bytes_per_session: 8,
            max_queued_bytes_per_stream: 4,
            ..WasmLimits::default()
        })
        .expect("governor");

        for _ in 0..32 {
            let stream_exact = governor
                .reserve_event_bytes(1, 0, Some(10), 4)
                .expect("stream exact limit");
            assert_eq!(
                governor
                    .reserve_event_bytes(1, 0, Some(10), 1)
                    .err()
                    .expect("limit+1 error"),
                "E_QUEUE_FULL: maxQueuedBytesPerStream reached"
            );

            let session_exact = governor
                .reserve_event_bytes(1, 0, Some(11), 4)
                .expect("session exact limit");
            assert_eq!(
                governor
                    .reserve_event_bytes(1, 0, Some(12), 1)
                    .err()
                    .expect("limit+1 error"),
                "E_QUEUE_FULL: maxQueuedBytesPerSession reached"
            );

            let other_session = governor
                .reserve_event_bytes(2, 0, Some(20), 4)
                .expect("other session remains isolated until global limit");
            assert_eq!(
                governor
                    .reserve_event_bytes(3, 0, Some(30), 1)
                    .err()
                    .expect("limit+1 error"),
                "E_QUEUE_FULL: maxQueuedBytesGlobal reached"
            );

            drop(other_session);
            drop(session_exact);
            drop(stream_exact);
            assert_eq!(
                governor.snapshot(1, Some(10)),
                super::GovernorSnapshot::default()
            );
            assert_eq!(
                governor.snapshot(2, Some(20)),
                super::GovernorSnapshot::default()
            );
        }
    }

    #[test]
    fn transferred_host_tokens_can_be_dropped_as_one_teardown_operation() {
        let governor = Governor::new(WasmLimits {
            max_queued_bytes_global: 8,
            max_queued_bytes_per_session: 8,
            max_queued_bytes_per_stream: 8,
            ..WasmLimits::default()
        })
        .expect("governor");

        for stream in 1..=8 {
            let reservation = governor
                .reserve_event_bytes(7, 0, Some(stream), 1)
                .expect("event byte");
            governor
                .transfer_to_host(reservation)
                .expect("host transfer");
        }
        assert_eq!(governor.snapshot(7, None).queued_bytes_global, 8);
        assert_eq!(governor.snapshot(7, None).host_tokens_active, 8);

        assert_eq!(governor.release_all_host_tokens(), 8);
        assert_eq!(governor.release_all_host_tokens(), 0);
        assert_eq!(
            governor.snapshot(7, None),
            super::GovernorSnapshot::default()
        );
    }

    #[test]
    fn configured_deadlines_preserve_exact_millisecond_values() {
        let limits = WasmLimits {
            backpressure_timeout_ms: 13,
            handshake_timeout_ms: 17,
            idle_timeout_ms: 29,
            ..WasmLimits::default()
        };
        let governor = Governor::new(limits.clone()).expect("governor");
        assert_eq!(governor.limits().backpressure_timeout_ms, 13);
        assert_eq!(governor.limits().handshake_timeout_ms, 17);
        assert_eq!(governor.limits().idle_timeout_ms, 29);
        assert_eq!(governor.limits(), limits);
    }

    #[test]
    fn timer_limits_reject_values_the_js_host_cannot_schedule() {
        let too_large = (i32::MAX as u64) + 1;
        for limits in [
            WasmLimits {
                backpressure_timeout_ms: too_large,
                ..WasmLimits::default()
            },
            WasmLimits {
                handshake_timeout_ms: too_large,
                idle_timeout_ms: too_large,
                ..WasmLimits::default()
            },
            WasmLimits {
                idle_timeout_ms: too_large,
                ..WasmLimits::default()
            },
        ] {
            assert!(Governor::new(limits)
                .err()
                .expect("timer overflow must be rejected")
                .contains("host timer range"));
        }
    }

    #[test]
    fn host_token_allocation_wraps_without_overwriting_live_reservations() {
        let governor = Governor::new(WasmLimits {
            max_queued_bytes_global: 8,
            max_queued_bytes_per_session: 8,
            max_queued_bytes_per_stream: 8,
            ..WasmLimits::default()
        })
        .expect("governor");
        governor.inner.borrow_mut().next_host_token = u32::MAX - 1;

        let transfer = |stream| {
            governor
                .transfer_to_host(
                    governor
                        .reserve_event_bytes(1, 0, Some(stream), 1)
                        .expect("reservation"),
                )
                .expect("collision-free token")
        };
        let before_wrap = transfer(1);
        let at_wrap = transfer(2);
        let after_wrap = transfer(3);
        assert_eq!(before_wrap, u32::MAX - 1);
        assert_eq!(at_wrap, u32::MAX);
        assert_eq!(after_wrap, 1);

        // Force allocation to revisit a live token. It must probe to the next
        // free token rather than replace token 1's reservation in the map.
        governor.inner.borrow_mut().next_host_token = 1;
        let collision_probe = transfer(4);
        assert_eq!(collision_probe, 2);
        let snapshot = governor.snapshot(1, None);
        assert_eq!(snapshot.host_tokens_active, 4);
        assert_eq!(snapshot.queued_bytes_global, 4);

        for token in [before_wrap, at_wrap, after_wrap, collision_probe] {
            assert!(governor.release_host_token(token));
        }
        assert_eq!(
            governor.snapshot(1, None),
            super::GovernorSnapshot::default()
        );
    }

    #[test]
    fn exhausted_host_token_namespace_fails_stably_and_releases_failed_transfer() {
        let governor = Governor::new(WasmLimits {
            max_queued_bytes_global: 2,
            max_queued_bytes_per_session: 2,
            max_queued_bytes_per_stream: 2,
            ..WasmLimits::default()
        })
        .expect("governor");
        governor.set_host_token_ceiling_for_test(1);

        let first = governor
            .transfer_to_host(
                governor
                    .reserve_event_bytes(1, 0, Some(1), 1)
                    .expect("first reservation"),
            )
            .expect("only token");
        let error = governor
            .transfer_to_host(
                governor
                    .reserve_event_bytes(1, 0, Some(2), 1)
                    .expect("second reservation"),
            )
            .expect_err("namespace exhaustion must not overwrite token 1");
        assert_eq!(
            error,
            "E_LIMIT_EXCEEDED: host reservation token space exhausted"
        );
        let snapshot = governor.snapshot(1, None);
        assert_eq!(snapshot.host_tokens_active, 1);
        assert_eq!(snapshot.queued_bytes_global, 1);

        assert!(governor.release_host_token(first));
        assert_eq!(
            governor.snapshot(1, None),
            super::GovernorSnapshot::default()
        );
    }

    #[test]
    fn limits_validation_rejects_zeros_and_inconsistent_relationships() {
        assert!(WasmLimits {
            max_sessions: 0,
            ..WasmLimits::default()
        }
        .validate()
        .unwrap_err()
        .contains("maxSessions"));

        assert!(WasmLimits {
            backpressure_timeout_ms: 0,
            ..WasmLimits::default()
        }
        .validate()
        .unwrap_err()
        .contains("backpressureTimeoutMs"));

        assert!(WasmLimits {
            max_queued_bytes_per_stream: 8,
            max_queued_bytes_per_session: 4,
            ..WasmLimits::default()
        }
        .validate()
        .unwrap_err()
        .contains("maxQueuedBytesPerStream"));

        assert!(WasmLimits {
            max_queued_bytes_per_session: 8,
            max_queued_bytes_global: 4,
            max_queued_bytes_per_stream: 2,
            ..WasmLimits::default()
        }
        .validate()
        .unwrap_err()
        .contains("maxQueuedBytesPerSession"));

        assert!(WasmLimits {
            max_streams_per_session_bidi: 8,
            max_streams_per_session_uni: 1,
            max_streams_global: 4,
            ..WasmLimits::default()
        }
        .validate()
        .unwrap_err()
        .contains("maxStreamsPerSessionBidi"));

        assert!(WasmLimits {
            max_streams_per_session_bidi: 1,
            max_streams_per_session_uni: 8,
            max_streams_global: 4,
            ..WasmLimits::default()
        }
        .validate()
        .unwrap_err()
        .contains("maxStreamsPerSessionUni"));

        assert!(WasmLimits {
            handshake_timeout_ms: 20,
            idle_timeout_ms: 10,
            ..WasmLimits::default()
        }
        .validate()
        .unwrap_err()
        .contains("handshakeTimeoutMs"));
    }

    #[test]
    fn zero_stream_and_queued_byte_caps_are_accepted_and_refuse_everything() {
        let governor = Governor::new(WasmLimits {
            max_streams_per_session_bidi: 0,
            max_streams_per_session_uni: 0,
            max_streams_global: 0,
            max_queued_bytes_global: 0,
            max_queued_bytes_per_session: 0,
            max_queued_bytes_per_stream: 0,
            ..WasmLimits::default()
        })
        .expect("zero caps are valid, as on native");

        assert_eq!(
            governor
                .reserve_stream(1, 0, StreamKind::Bidi)
                .err()
                .as_deref(),
            Some("E_LIMIT_EXCEEDED: maxStreamsGlobal reached")
        );
        assert!(governor.reserve_event_bytes(1, 0, None, 1).is_err());
        assert!(governor.reserve_event_bytes(1, 0, Some(1), 1).is_err());
        assert_eq!(governor.available_event_bytes(1, 0, Some(1)), 0);
        // A zero-length event (a FIN) still fits.
        assert!(governor.reserve_event_bytes(1, 0, Some(1), 0).is_ok());

        let per_session_only = Governor::new(WasmLimits {
            max_streams_per_session_bidi: 0,
            max_queued_bytes_per_stream: 0,
            ..WasmLimits::default()
        })
        .expect("zero per-session caps are valid");
        assert_eq!(
            per_session_only
                .reserve_stream(1, 0, StreamKind::Bidi)
                .err()
                .as_deref(),
            Some("E_LIMIT_EXCEEDED: maxStreamsPerSessionBidi reached")
        );
        assert!(per_session_only
            .reserve_stream(1, 0, StreamKind::Uni)
            .is_ok());
        assert!(per_session_only
            .reserve_event_bytes(1, 0, Some(2), 1)
            .is_err());
        assert!(per_session_only.reserve_event_bytes(1, 0, None, 1).is_ok());
    }

    #[test]
    fn rate_limit_validation_rejects_handshake_and_datagram_burst_below_rate() {
        assert!(WasmRateLimits {
            handshakes_burst: 1,
            handshakes_per_sec: 2,
            ..WasmRateLimits::default()
        }
        .validate()
        .unwrap_err()
        .contains("handshakesBurst"));

        assert!(WasmRateLimits {
            datagrams_ingress_burst: 1,
            datagrams_ingress_per_sec: 2,
            ..WasmRateLimits::default()
        }
        .validate()
        .unwrap_err()
        .contains("datagramsIngressBurst"));
    }

    #[test]
    fn rate_limit_pure_ipv6_peer_isolation_and_bucket_capacity() {
        use std::net::Ipv6Addr;

        let now = Instant::now();
        let mut limiter = PeerRateLimiter::new(
            WasmRateLimits {
                handshakes_per_sec: 1,
                handshakes_burst: 1,
                stream_opens_per_sec: 1,
                stream_opens_burst: 1,
                datagrams_ingress_per_sec: 1,
                datagrams_ingress_burst: 1,
            },
            &WasmLimits {
                max_sessions: 1,
                max_handshakes_in_flight: 1,
                handshake_timeout_ms: 10,
                idle_timeout_ms: 1_000,
                ..WasmLimits::default()
            },
        )
        .expect("rate limiter");

        let v6_a = SocketAddr::new(IpAddr::V6(Ipv6Addr::LOCALHOST), 4000);
        let v6_b = SocketAddr::new(IpAddr::V6("2001:db8::1".parse::<Ipv6Addr>().unwrap()), 4000);
        assert!(limiter
            .check(now, v6_a, RateLimitDimension::Handshake)
            .is_ok());
        assert!(limiter
            .check(now, v6_b, RateLimitDimension::Handshake)
            .is_ok());
        // Every bucket is pinned by a live connection, so none may be evicted
        // to admit a newcomer (idle zero-owner buckets would be).
        limiter.attach_connection(1000, v6_a, now).expect("attach");
        limiter.attach_connection(1001, v6_b, now).expect("attach");

        // max_buckets = max(1*2, 1*2, 64) = 64; fill remaining capacity then trip.
        // One address per /24 so this exercises the per-IP bucket cap rather
        // than the aggregate bucket the whole block would otherwise share.
        for i in 0..62u8 {
            let peer = SocketAddr::from((Ipv4Addr::new(10, 0, i, 1), 4000));
            assert!(
                limiter
                    .check(now, peer, RateLimitDimension::Handshake)
                    .is_ok(),
                "peer {i} should fit under bucket cap"
            );
            limiter
                .attach_connection(2000 + u32::from(i), peer, now)
                .expect("attach");
        }
        let overflow = SocketAddr::from((Ipv4Addr::new(10, 1, 0, 1), 4000));
        assert_eq!(
            limiter
                .check(now, overflow, RateLimitDimension::DatagramIngress)
                .err()
                .as_deref(),
            Some("E_RATE_LIMITED: peer rate limit bucket capacity reached")
        );
        assert!(limiter.snapshot().rate_limited_datagram_ingress_count > 0);
    }

    fn distinct_source(i: u32) -> SocketAddr {
        // One address per /24 so per-IP and prefix tables fill at the same rate.
        SocketAddr::from((Ipv4Addr::new(10, (i >> 8) as u8, (i & 0xff) as u8, 1), 4000))
    }

    fn lru_limiter() -> PeerRateLimiter {
        PeerRateLimiter::new(
            WasmRateLimits {
                handshakes_per_sec: 1,
                handshakes_burst: 1,
                ..WasmRateLimits::default()
            },
            &WasmLimits::default(),
        )
        .expect("rate limiter")
    }

    #[test]
    fn full_bucket_table_admits_a_new_peer_by_evicting_the_lru_idle_bucket() {
        let now = Instant::now();
        let mut limiter = lru_limiter();
        let cap = limiter.max_buckets;
        assert_eq!(cap, 4000);
        for i in 0..cap as u32 {
            let at = now + Duration::from_micros(u64::from(i));
            assert!(limiter
                .check(at, distinct_source(i), RateLimitDimension::Handshake)
                .is_ok());
        }
        assert_eq!(limiter.snapshot().bucket_count, cap);
        assert_eq!(limiter.snapshot().prefix_bucket_count, cap);

        let later = now + Duration::from_millis(10);
        assert!(
            limiter
                .check(
                    later,
                    distinct_source(cap as u32),
                    RateLimitDimension::Handshake
                )
                .is_ok(),
            "a new peer must be admitted when the table is full"
        );
        let snapshot = limiter.snapshot();
        assert_eq!(snapshot.bucket_count, cap);
        assert_eq!(snapshot.prefix_bucket_count, cap);
        // The least recently used bucket (source 0) was the one evicted.
        let evicted = PeerKey::from_socket_addr(distinct_source(0));
        let newest = PeerKey::from_socket_addr(distinct_source(cap as u32 - 1));
        assert!(!limiter.buckets.contains_key(&evicted));
        assert!(limiter.buckets.contains_key(&newest));
    }

    #[test]
    fn full_bucket_table_sweeps_all_idle_buckets_in_one_pass() {
        let now = Instant::now();
        let mut limiter = lru_limiter();
        let cap = limiter.max_buckets as u32;
        for i in 0..cap {
            let _ = limiter.check(now, distinct_source(i), RateLimitDimension::Handshake);
        }
        let after_ttl = now + Duration::from_secs(61);
        assert!(limiter
            .check(
                after_ttl,
                distinct_source(cap),
                RateLimitDimension::Handshake
            )
            .is_ok());
        assert_eq!(limiter.snapshot().bucket_count, 1);
        assert_eq!(limiter.snapshot().prefix_bucket_count, 1);
        assert!(limiter.eviction_visits > 0, "the counter must see the pass");
    }

    #[test]
    fn full_bucket_table_never_evicts_an_owned_bucket() {
        let now = Instant::now();
        let mut limiter = lru_limiter();
        let cap = limiter.max_buckets as u32;
        // The oldest source owns a live connection.
        limiter
            .attach_connection(1, distinct_source(0), now)
            .expect("attach");
        for i in 1..cap {
            let at = now + Duration::from_micros(u64::from(i));
            assert!(limiter
                .check(at, distinct_source(i), RateLimitDimension::Handshake)
                .is_ok());
        }
        let later = now + Duration::from_millis(10);
        for extra in 0..10 {
            assert!(limiter
                .check(
                    later,
                    distinct_source(cap + extra),
                    RateLimitDimension::Handshake
                )
                .is_ok());
        }
        let owned = PeerKey::from_socket_addr(distinct_source(0));
        assert_eq!(limiter.buckets.get(&owned).map(|b| b.owner_count), Some(1));
        assert!(limiter.prefix_buckets.contains_key(&owned.aggregate()));
        assert_eq!(limiter.snapshot().bucket_count, cap as usize);
    }

    #[test]
    fn bucket_checks_below_capacity_scan_nothing_and_a_staying_source_stays_limited() {
        let now = Instant::now();
        let mut limiter = lru_limiter();
        let stay = distinct_source(7);
        for i in 0..100 {
            let _ = limiter.check(now, distinct_source(i), RateLimitDimension::Handshake);
        }
        assert_eq!(
            limiter.eviction_visits, 0,
            "no table scan below the capacity"
        );
        // Burst 1: the stay-source spent its token above, so it is limited.
        assert!(limiter
            .check(now, stay, RateLimitDimension::Handshake)
            .is_err());
        // Even long after the idle TTL, a check below capacity scans nothing.
        let much_later = now + Duration::from_secs(3600);
        assert!(limiter
            .check(much_later, stay, RateLimitDimension::Handshake)
            .is_ok());
        assert!(limiter
            .check(much_later, stay, RateLimitDimension::Handshake)
            .is_err());
        assert_eq!(limiter.eviction_visits, 0);
    }

    #[test]
    fn peer_key_aggregates_to_slash24_and_slash64() {
        let key = |s: &str| PeerKey::from_socket_addr(SocketAddr::new(s.parse().unwrap(), 443));
        let agg = |s: &str| key(s).aggregate().0.to_string();

        assert_eq!(agg("203.0.113.7"), "203.0.113.0");
        assert_eq!(agg("203.0.113.255"), "203.0.113.0");
        assert_ne!(agg("203.0.113.7"), agg("203.0.114.7"));

        assert_eq!(agg("2001:db8:1:2:3:4:5:6"), "2001:db8:1:2::");
        assert_eq!(agg("2001:db8:1:2::ffff"), "2001:db8:1:2::");
        assert_ne!(agg("2001:db8:1:2::1"), agg("2001:db8:1:3::1"));

        // v4-mapped v6 addresses fold onto the v4 aggregate, matching PeerKey.
        assert_eq!(agg("::ffff:203.0.113.7"), "203.0.113.0");
    }

    #[test]
    fn rate_limit_aggregates_a_flood_spread_across_one_prefix() {
        let now = Instant::now();
        let limits = WasmRateLimits {
            handshakes_per_sec: 2,
            handshakes_burst: 2,
            stream_opens_per_sec: 2,
            stream_opens_burst: 2,
            datagrams_ingress_per_sec: 2,
            datagrams_ingress_burst: 2,
        };
        let mut limiter =
            PeerRateLimiter::new(limits.clone(), &WasmLimits::default()).expect("rate limiter");

        // Per-IP burst is 2, so 200 fresh addresses would buy 400 handshakes
        // without aggregation. The shared /24 caps the block at burst * 8.
        let allowed = (0..200u8)
            .filter(|i| {
                let peer = SocketAddr::from((Ipv4Addr::new(198, 51, 100, *i), 443));
                limiter
                    .check(now, peer, RateLimitDimension::Handshake)
                    .is_ok()
            })
            .count();
        assert_eq!(
            allowed,
            (limits.handshakes_burst * AGGREGATE_RATE_MULTIPLIER) as usize
        );

        let snapshot = limiter.snapshot();
        assert!(snapshot.rate_limited_by_prefix_count > 0);
        assert_eq!(snapshot.rate_limited_handshake_count, 200 - allowed as u64);
        // One aggregate bucket covered every one of those addresses.
        assert_eq!(snapshot.prefix_bucket_count, 1);

        // A neighbouring /24 is unaffected: aggregation must not become a
        // global limit.
        let neighbour = SocketAddr::from((Ipv4Addr::new(198, 51, 101, 1), 443));
        assert!(limiter
            .check(now, neighbour, RateLimitDimension::Handshake)
            .is_ok());
        assert_eq!(limiter.snapshot().prefix_bucket_count, 2);

        // The rejection names the prefix so operators can tell the two apart.
        let same_block = SocketAddr::from((Ipv4Addr::new(198, 51, 100, 250), 443));
        let err = limiter
            .check(now, same_block, RateLimitDimension::Handshake)
            .expect_err("prefix exhausted");
        assert!(err.contains("E_RATE_LIMITED"));
        assert!(err.contains("network prefix"));
    }

    #[test]
    fn rate_limit_aggregate_refills_and_does_not_charge_rejected_requests() {
        let now = Instant::now();
        let limits = WasmRateLimits {
            handshakes_per_sec: 1,
            handshakes_burst: 1,
            stream_opens_per_sec: 1,
            stream_opens_burst: 1,
            datagrams_ingress_per_sec: 1,
            datagrams_ingress_burst: 1,
        };
        let mut limiter =
            PeerRateLimiter::new(limits, &WasmLimits::default()).expect("rate limiter");

        // Drain the /24 aggregate (burst 1 * 8) using eight distinct addresses.
        for i in 0..8u8 {
            let peer = SocketAddr::from((Ipv4Addr::new(192, 0, 2, i), 443));
            assert!(limiter
                .check(now, peer, RateLimitDimension::Handshake)
                .is_ok());
        }
        let blocked = SocketAddr::from((Ipv4Addr::new(192, 0, 2, 100), 443));
        assert!(limiter
            .check(now, blocked, RateLimitDimension::Handshake)
            .is_err());

        // The rejected request must not have spent the fresh per-IP token: once
        // the aggregate refills, that address gets its full per-IP burst.
        let later = now + Duration::from_secs(10);
        assert!(limiter
            .check(later, blocked, RateLimitDimension::Handshake)
            .is_ok());

        // Aggregation is per dimension: draining handshakes leaves datagram
        // ingress for the same block untouched.
        let peer = SocketAddr::from((Ipv4Addr::new(192, 0, 2, 1), 443));
        assert!(limiter
            .check(now, peer, RateLimitDimension::DatagramIngress)
            .is_ok());
    }

    #[test]
    fn rate_limit_reattach_replaces_owner_and_connection_checks_all_dimensions() {
        let now = Instant::now();
        let mut limiter = PeerRateLimiter::new(
            WasmRateLimits {
                handshakes_per_sec: 8,
                handshakes_burst: 8,
                stream_opens_per_sec: 8,
                stream_opens_burst: 8,
                datagrams_ingress_per_sec: 8,
                datagrams_ingress_burst: 8,
            },
            &WasmLimits {
                max_sessions: 4,
                max_handshakes_in_flight: 4,
                handshake_timeout_ms: 10,
                idle_timeout_ms: 50,
                ..WasmLimits::default()
            },
        )
        .expect("rate limiter");
        let peer_a = SocketAddr::from((Ipv4Addr::new(127, 0, 0, 1), 4000));
        let peer_b = SocketAddr::from((Ipv4Addr::new(127, 0, 0, 2), 4000));

        limiter.attach_connection(1, peer_a, now).expect("attach A");
        limiter
            .attach_connection(1, peer_b, now)
            .expect("reattach same conn id to B");
        assert!(limiter
            .check_connection(now, 1, RateLimitDimension::Handshake)
            .is_ok());
        assert!(limiter
            .check_connection(now, 1, RateLimitDimension::StreamOpen)
            .is_ok());
        assert!(limiter
            .check_connection(now, 1, RateLimitDimension::DatagramIngress)
            .is_ok());
    }

    #[test]
    fn transfer_to_host_rejects_non_queued_and_already_consumed_reservations() {
        let governor = Governor::new(WasmLimits {
            max_queued_bytes_global: 8,
            max_queued_bytes_per_session: 8,
            max_queued_bytes_per_stream: 8,
            ..WasmLimits::default()
        })
        .expect("governor");

        let handshake = governor.reserve_handshake().expect("handshake");
        assert_eq!(
            governor.transfer_to_host(handshake).err().as_deref(),
            Some("E_INTERNAL: only queued-byte reservations can transfer to host")
        );

        let mut consumed = governor
            .reserve_event_bytes(1, 0, Some(1), 1)
            .expect("queued");
        consumed.clear_kind_for_test();
        assert_eq!(
            governor.transfer_to_host(consumed).err().as_deref(),
            Some("E_INTERNAL: reservation already consumed")
        );

        let mut missing_inner = governor
            .reserve_event_bytes(1, 0, Some(2), 1)
            .expect("queued");
        missing_inner.clear_inner_for_test();
        assert_eq!(
            governor.transfer_to_host(missing_inner).err().as_deref(),
            Some("E_INTERNAL: reservation missing governor")
        );
    }

    #[test]
    fn available_event_bytes_and_partial_stream_release_cover_remaining_branches() {
        let governor = Governor::new(WasmLimits {
            max_queued_bytes_global: 10,
            max_queued_bytes_per_session: 8,
            max_queued_bytes_per_stream: 4,
            max_streams_per_session_bidi: 3,
            max_streams_per_session_uni: 3,
            max_streams_global: 8,
            ..WasmLimits::default()
        })
        .expect("governor");

        assert_eq!(governor.available_event_bytes(1, 0, Some(1)), 4);
        let keep = governor
            .reserve_event_bytes(1, 0, Some(1), 2)
            .expect("partial stream fill");
        assert_eq!(governor.available_event_bytes(1, 0, Some(1)), 2);
        assert_eq!(governor.available_event_bytes(1, 0, None), 6);

        let s1 = governor
            .reserve_stream(1, 0, StreamKind::Bidi)
            .expect("stream 1");
        let s2 = governor
            .reserve_stream(1, 0, StreamKind::Bidi)
            .expect("stream 2");
        drop(s1);
        // Dropping one of two streams exercises the >1 decrement path.
        assert_eq!(governor.snapshot(1, None).streams_active_global, 1);
        drop(s2);
        drop(keep);
        assert_eq!(
            governor.snapshot(1, Some(1)),
            super::GovernorSnapshot::default()
        );
    }
}
