//! Per-IP / aggregate peer rate limiter core state and admission.

use super::*;

#[derive(Debug)]
pub struct PeerRateLimiter {
    pub(super) rate_limits: WasmRateLimits,
    pub(super) idle_ttl: Duration,
    pub(super) max_buckets: usize,
    pub(super) buckets: HashMap<PeerKey, PeerBucket>,
    pub(super) prefix_buckets: HashMap<PrefixKey, PeerBucket>,
    pub(super) connection_owners: HashMap<u32, PeerKey>,
    pub(super) rate_limited_handshake_count: u64,
    pub(super) rate_limited_stream_open_count: u64,
    pub(super) rate_limited_datagram_ingress_count: u64,
    pub(super) rate_limited_by_prefix_count: u64,
    /// Entries visited by eviction passes (tests assert the hot path is 0).
    #[cfg(test)]
    pub(super) eviction_visits: usize,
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

    pub(super) fn bucket_cap(limits: &WasmLimits) -> usize {
        limits
            .max_sessions
            .saturating_mul(2)
            .max(limits.max_handshakes_in_flight.saturating_mul(2))
            .max(MIN_RATE_LIMIT_BUCKET_CAP)
    }

    pub(super) fn check_peer(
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
}
