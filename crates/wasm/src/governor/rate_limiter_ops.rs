//! Peer rate limiter connection tracking, pruning, and snapshot methods.

use super::*;

impl PeerRateLimiter {
    pub(super) fn ensure_bucket(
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
    pub(super) fn ensure_prefix_bucket(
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

    pub(super) fn decrement_owner(&mut self, peer: PeerKey, now: Instant) {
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
    pub(super) fn make_room<K: Copy + Eq + std::hash::Hash>(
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

    pub(super) fn bump_counter(&mut self, dimension: RateLimitDimension) {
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
