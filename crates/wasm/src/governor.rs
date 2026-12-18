use std::borrow::Cow;
use std::cell::RefCell;
use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::rc::Rc;

use web_time::{Duration, Instant};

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

    /// The text callers report. Static, so a refusal on the flood path
    /// allocates nothing.
    pub fn message(self) -> &'static str {
        use RateLimitDimension::{DatagramIngress, Handshake, StreamOpen};
        match self {
            Self::MissingOwner(Handshake) => {
                "E_INTERNAL: missing peer ownership for handshakes rate limiting"
            }
            Self::MissingOwner(StreamOpen) => {
                "E_INTERNAL: missing peer ownership for streamOpens rate limiting"
            }
            Self::MissingOwner(DatagramIngress) => {
                "E_INTERNAL: missing peer ownership for datagramsIngress rate limiting"
            }
            Self::MissingSessionOwner => "E_INTERNAL: missing peer ownership for session limiting",
            Self::Limited(Handshake) => "E_RATE_LIMITED: handshakes rate limit reached",
            Self::Limited(StreamOpen) => "E_RATE_LIMITED: streamOpens rate limit reached",
            Self::Limited(DatagramIngress) => "E_RATE_LIMITED: datagramsIngress rate limit reached",
            Self::PrefixLimited(Handshake) => {
                "E_RATE_LIMITED: handshakes rate limit reached for the peer's network prefix"
            }
            Self::PrefixLimited(StreamOpen) => {
                "E_RATE_LIMITED: streamOpens rate limit reached for the peer's network prefix"
            }
            Self::PrefixLimited(DatagramIngress) => {
                "E_RATE_LIMITED: datagramsIngress rate limit reached for the peer's network prefix"
            }
            Self::BucketCapacity => "E_RATE_LIMITED: peer rate limit bucket capacity reached",
            Self::PrefixBucketCapacity => {
                "E_RATE_LIMITED: peer prefix rate limit bucket capacity reached"
            }
            Self::OpenSessions => "E_RATE_LIMITED: open sessions per IP limit reached",
        }
    }
}

impl std::fmt::Display for RateLimitError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.message())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum RateLimitDimension {
    Handshake,
    StreamOpen,
    DatagramIngress,
}

impl RateLimitDimension {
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
mod limits;
mod rate_bucket;
mod rate_limiter;
mod rate_limiter_ops;

use budget::{Armed, GovernorInner, HostToken, ReservationKind};
pub use budget::{Governor, GovernorSnapshot, Reservation, StreamKind};
pub use limits::{WasmLimits, WasmRateLimits};
use rate_bucket::{PeerBucket, PeerKey, PrefixKey, TokenBucketConfig};
pub use rate_limiter::PeerRateLimiter;

#[cfg(test)]
#[path = "governor_tests.rs"]
mod tests;
