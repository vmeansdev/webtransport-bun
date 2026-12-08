//! Per-IP and aggregate token-bucket state for WASM rate limiting.

use super::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) struct PeerKey(pub(super) IpAddr);

impl PeerKey {
    pub(super) fn from_socket_addr(addr: SocketAddr) -> Self {
        match addr.ip() {
            IpAddr::V4(ip) => Self(IpAddr::V4(ip)),
            IpAddr::V6(ip) => match ip.to_ipv4_mapped() {
                Some(mapped) => Self(IpAddr::V4(mapped)),
                None => Self(IpAddr::V6(ip)),
            },
        }
    }

    /// Network address of the aggregate this peer belongs to.
    pub(super) fn aggregate(self) -> PrefixKey {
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
pub(super) struct PrefixKey(pub(super) IpAddr);

#[derive(Clone, Copy, Debug)]
pub(super) struct TokenBucketConfig {
    pub(super) rate_per_sec: u32,
    pub(super) burst: u32,
}

#[derive(Clone, Debug)]
pub(super) struct TokenBucketState {
    pub(super) tokens_fp: u128,
    pub(super) last_refill: Instant,
}

impl TokenBucketState {
    pub(super) fn new(now: Instant, config: TokenBucketConfig) -> Self {
        Self {
            tokens_fp: u128::from(config.burst) * RATE_LIMIT_FP_SCALE,
            last_refill: now,
        }
    }

    /// Refill, then report whether a token is available without taking it.
    /// Split from [`Self::spend`] so a request that must satisfy several
    /// buckets can check them all before charging any.
    pub(super) fn peek(&mut self, now: Instant, config: TokenBucketConfig) -> bool {
        self.refill(now, config);
        self.tokens_fp >= RATE_LIMIT_FP_SCALE
    }

    /// Take the token a preceding [`Self::peek`] found.
    pub(super) fn spend(&mut self) {
        self.tokens_fp = self.tokens_fp.saturating_sub(RATE_LIMIT_FP_SCALE);
    }

    pub(super) fn refill(&mut self, now: Instant, config: TokenBucketConfig) {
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
pub(super) struct PeerBucket {
    pub(super) handshakes: TokenBucketState,
    pub(super) stream_opens: TokenBucketState,
    pub(super) datagrams_ingress: TokenBucketState,
    pub(super) owner_count: usize,
    pub(super) last_touched: Instant,
}

impl PeerBucket {
    pub(super) fn new(now: Instant, rate_limits: &WasmRateLimits) -> Self {
        Self::with_config(now, rate_limits, RateLimitDimension::bucket_config)
    }

    /// A fresh aggregate bucket, starting at the (larger) aggregate burst so a
    /// prefix's first requests are not charged against a single host's budget.
    pub(super) fn new_aggregate(now: Instant, rate_limits: &WasmRateLimits) -> Self {
        Self::with_config(
            now,
            rate_limits,
            RateLimitDimension::aggregate_bucket_config,
        )
    }

    pub(super) fn with_config(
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

    pub(super) fn bucket_mut(&mut self, dimension: RateLimitDimension) -> &mut TokenBucketState {
        match dimension {
            RateLimitDimension::Handshake => &mut self.handshakes,
            RateLimitDimension::StreamOpen => &mut self.stream_opens,
            RateLimitDimension::DatagramIngress => &mut self.datagrams_ingress,
        }
    }
}
