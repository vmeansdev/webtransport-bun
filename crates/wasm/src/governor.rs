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
        // native; see LIMIT_FLOORS in packages/webtransport/src/shared/options/limit-ranges.ts.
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

/// Why the peer rate limiter refused. `Display` is the text callers report.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RateLimitError {
    /// The connection has no owning peer, so nothing can be charged.
    MissingOwner(RateLimitDimension),
    /// The connection has no owning peer to hold a session slot.
    MissingSessionOwner,
    /// The peer's own bucket is empty.
    Limited(RateLimitDimension),
    /// The bucket of the peer's network prefix is empty.
    PrefixLimited(RateLimitDimension),
    /// No room for another peer's bucket.
    BucketCapacity,
    /// No room for another prefix's bucket.
    PrefixBucketCapacity,
    /// The peer holds its whole allowance of open sessions.
    OpenSessions,
}

impl RateLimitError {
    /// A refusal the peer earned, as opposed to the limiter losing track of
    /// the connection.
    pub fn is_rate_limited(self) -> bool {
        !matches!(self, Self::MissingOwner(_) | Self::MissingSessionOwner)
    }
}

impl std::fmt::Display for RateLimitError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::MissingOwner(dimension) => write!(
                f,
                "E_INTERNAL: missing peer ownership for {} rate limiting",
                dimension.error_label()
            ),
            Self::MissingSessionOwner => {
                f.write_str("E_INTERNAL: missing peer ownership for session limiting")
            }
            Self::Limited(dimension) => write!(
                f,
                "E_RATE_LIMITED: {} rate limit reached",
                dimension.error_label()
            ),
            Self::PrefixLimited(dimension) => write!(
                f,
                "E_RATE_LIMITED: {} rate limit reached for the peer's network prefix",
                dimension.error_label()
            ),
            Self::BucketCapacity => {
                f.write_str("E_RATE_LIMITED: peer rate limit bucket capacity reached")
            }
            Self::PrefixBucketCapacity => {
                f.write_str("E_RATE_LIMITED: peer prefix rate limit bucket capacity reached")
            }
            Self::OpenSessions => f.write_str("E_RATE_LIMITED: open sessions per IP limit reached"),
        }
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

mod budget;
mod budget_streams;
mod budget_tokens;
mod rate_bucket;
mod rate_limiter;
mod rate_limiter_ops;

pub use budget::{Governor, GovernorSnapshot, Reservation, StreamKind};
use budget::{GovernorInner, HostToken, ReservationKind};
use rate_bucket::{PeerBucket, PeerKey, PrefixKey, TokenBucketConfig};
pub use rate_limiter::PeerRateLimiter;

#[cfg(test)]
#[path = "governor_tests.rs"]
mod tests;
