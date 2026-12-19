//! Per-IP / aggregate peer rate limiter core state and admission.

use std::collections::HashSet;

use super::*;

#[derive(Debug)]
pub struct PeerRateLimiter {
    pub(super) rate_limits: WasmRateLimits,
    pub(super) idle_ttl: Duration,
    pub(super) max_buckets: usize,
    pub(super) buckets: HashMap<PeerKey, PeerBucket>,
    pub(super) prefix_buckets: HashMap<PrefixKey, PeerBucket>,
    pub(super) connection_owners: HashMap<u32, PeerKey>,
    /// Sessions each peer address holds open, capped at `handshakesBurst` as
    /// native caps them. Entries exist only while the count is nonzero.
    pub(super) open_sessions: HashMap<PeerKey, u32>,
    /// The sessions each connection holds a slot for, so a slot is released
    /// at most once and whatever a connection still holds goes with it.
    pub(super) session_slots: HashMap<u32, HashSet<u64>>,
    pub(super) rate_limited_handshake_count: u64,
    pub(super) rate_limited_stream_open_count: u64,
    pub(super) rate_limited_datagram_ingress_count: u64,
    pub(super) rate_limited_by_prefix_count: u64,
    /// Entries visited by eviction passes (tests assert the hot path is 0).
    #[cfg(test)]
    pub(super) eviction_visits: usize,
}

impl PeerRateLimiter {
    // Exception (T2, proposal-p4 4.73): re-validates limits Governor::new
    // already checked; see the note on Governor::new. Expires with a third
    // constructor taking the same limits or a validated-options type.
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
            open_sessions: HashMap::new(),
            session_slots: HashMap::new(),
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
    ) -> Result<(), RateLimitError> {
        self.check_peer(now, PeerKey::from_socket_addr(source), dimension)
    }

    pub fn check_connection(
        &mut self,
        now: Instant,
        conn: u32,
        dimension: RateLimitDimension,
    ) -> Result<(), RateLimitError> {
        let Some(peer) = self.connection_owners.get(&conn).copied() else {
            return Err(RateLimitError::MissingOwner(dimension));
        };
        self.check_peer(now, peer, dimension)
    }

    pub fn attach_connection(
        &mut self,
        conn: u32,
        source: SocketAddr,
        now: Instant,
    ) -> Result<(), RateLimitError> {
        self.release_sessions_of(conn);
        if let Some(previous) = self.connection_owners.remove(&conn) {
            self.decrement_owner(previous, now);
        }
        let peer = PeerKey::from_socket_addr(source);
        // Both buckets must exist before either is owned: a refusal from the
        // second would otherwise leave the first pinned with no connection
        // recorded to release it.
        self.ensure_bucket(now, peer, RateLimitDimension::Handshake)?;
        // The aggregate bucket is pinned by live connections too, so an active
        // prefix cannot idle out and hand an attacker a fresh full bucket.
        self.ensure_prefix_bucket(now, peer.aggregate(), RateLimitDimension::Handshake)?;
        for bucket in [
            self.buckets.get_mut(&peer),
            self.prefix_buckets.get_mut(&peer.aggregate()),
        ]
        .into_iter()
        .flatten()
        {
            bucket.owner_count = bucket.owner_count.saturating_add(1);
            bucket.last_touched = now;
        }
        self.connection_owners.insert(conn, peer);
        Ok(())
    }

    pub fn release_connection(&mut self, conn: u32, now: Instant) {
        self.release_sessions_of(conn);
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
        self.open_sessions.clear();
        self.session_slots.clear();
    }

    /// Take one of the peer's open-session slots for `session_id` on `conn`.
    /// Past `handshakesBurst` open sessions from one address the session is
    /// refused with `E_RATE_LIMITED`, as native refuses it. Taking a slot the
    /// session already holds is a no-op.
    pub fn acquire_session(&mut self, conn: u32, session_id: u64) -> Result<(), RateLimitError> {
        let Some(peer) = self.connection_owners.get(&conn).copied() else {
            return Err(RateLimitError::MissingSessionOwner);
        };
        if self
            .session_slots
            .get(&conn)
            .is_some_and(|held| held.contains(&session_id))
        {
            return Ok(());
        }
        let open = self.open_sessions.entry(peer).or_insert(0);
        // `handshakesBurst` is at least 1, so a refused peer's entry is never
        // a fresh zero left behind.
        if *open >= self.rate_limits.handshakes_burst {
            self.bump_counter(RateLimitDimension::Handshake);
            return Err(RateLimitError::OpenSessions);
        }
        *open += 1;
        self.session_slots
            .entry(conn)
            .or_default()
            .insert(session_id);
        Ok(())
    }

    /// Give back the slot `session_id` holds; a no-op if it holds none.
    pub fn release_session(&mut self, conn: u32, session_id: u64) {
        let Some(held) = self.session_slots.get_mut(&conn) else {
            return;
        };
        if !held.remove(&session_id) {
            return;
        }
        if held.is_empty() {
            self.session_slots.remove(&conn);
        }
        if let Some(&peer) = self.connection_owners.get(&conn) {
            self.decrement_open_sessions(peer, 1);
        }
    }

    fn release_sessions_of(&mut self, conn: u32) {
        let Some(held) = self.session_slots.remove(&conn) else {
            return;
        };
        if let Some(&peer) = self.connection_owners.get(&conn) {
            self.decrement_open_sessions(peer, held.len());
        }
    }

    fn decrement_open_sessions(&mut self, peer: PeerKey, by: usize) {
        if let Some(open) = self.open_sessions.get_mut(&peer) {
            *open = open.saturating_sub(u32::try_from(by).unwrap_or(u32::MAX));
            if *open == 0 {
                self.open_sessions.remove(&peer);
            }
        }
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
    ) -> Result<(), RateLimitError> {
        let peer_config = dimension.bucket_config(&self.rate_limits);
        let prefix_config = dimension.aggregate_bucket_config(&self.rate_limits);

        // Both the per-IP bucket and the aggregate it belongs to must have a
        // token. They are refilled and peeked before either is charged, so a
        // rejected request never leaves the other bucket short.
        self.ensure_bucket(now, peer, dimension)?;
        self.ensure_prefix_bucket(now, peer.aggregate(), dimension)?;

        // Both entries exist now, so the entry API only looks them up; it
        // holds the two disjoint borrows at once instead of looking each
        // bucket up again to charge it.
        let rate_limits = &self.rate_limits;
        let peer_bucket = self
            .buckets
            .entry(peer)
            .or_insert_with(|| PeerBucket::new(now, rate_limits));
        let prefix_bucket = self
            .prefix_buckets
            .entry(peer.aggregate())
            .or_insert_with(|| PeerBucket::new_aggregate(now, rate_limits));
        peer_bucket.last_touched = now;
        prefix_bucket.last_touched = now;
        let peer_ready = peer_bucket.bucket_mut(dimension).peek(now, peer_config);
        let prefix_ready = prefix_bucket.bucket_mut(dimension).peek(now, prefix_config);

        if peer_ready && prefix_ready {
            peer_bucket.bucket_mut(dimension).spend();
            prefix_bucket.bucket_mut(dimension).spend();
            return Ok(());
        }

        self.bump_counter(dimension);
        if !prefix_ready {
            self.rate_limited_by_prefix_count = self.rate_limited_by_prefix_count.saturating_add(1);
            return Err(RateLimitError::PrefixLimited(dimension));
        }
        Err(RateLimitError::Limited(dimension))
    }
}
