use super::*;
use std::net::SocketAddr;

#[derive(Clone, Debug)]
pub(super) struct TokenBucket {
    rate_per_sec: u64,
    pub(super) burst: u64,
    tokens: f64,
    last_ms: Option<u64>,
}

impl TokenBucket {
    pub(super) fn new(rate_per_sec: u64, burst: u64) -> Self {
        Self {
            rate_per_sec,
            burst,
            tokens: burst as f64,
            last_ms: None,
        }
    }

    pub(super) fn allow_at(&mut self, now_ms: u64) -> bool {
        if self.burst == 0 {
            return false;
        }
        if let Some(last_ms) = self.last_ms {
            let elapsed_ms = now_ms.saturating_sub(last_ms);
            self.tokens = f64::min(
                self.burst as f64,
                self.tokens + elapsed_ms as f64 * (self.rate_per_sec as f64 / 1000.0),
            );
        } else {
            self.tokens = self.burst as f64;
        }
        self.last_ms = Some(now_ms);
        if self.tokens < 1.0 {
            return false;
        }
        self.tokens -= 1.0;
        true
    }
}

fn prefix_key_for(address: SocketAddr) -> PrefixKey {
    match address.ip() {
        std::net::IpAddr::V4(ip) => {
            let octets = ip.octets();
            PrefixKey::V4(u32::from_be_bytes([octets[0], octets[1], octets[2], 0]))
        }
        std::net::IpAddr::V6(ip) => {
            let octets = ip.octets();
            PrefixKey::V6(u64::from_be_bytes([
                octets[0], octets[1], octets[2], octets[3], octets[4], octets[5], octets[6],
                octets[7],
            ]))
        }
    }
}

pub(super) fn admit_handshake(
    shared: &SharedState,
    now_ms: u64,
    remote_address: SocketAddr,
) -> bool {
    let mut bucket = shared
        .handshake_bucket
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if !bucket.allow_at(now_ms) {
        let mut counters = shared
            .counters
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        counters.rate_limited_count += 1;
        return false;
    }
    drop(bucket);
    let prefix_key = prefix_key_for(remote_address);
    let mut prefix_buckets = shared
        .handshake_prefix_buckets
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let prefix_bucket = prefix_buckets.entry(prefix_key).or_insert_with(|| {
        TokenBucket::new(
            shared.settings.rate_limits.handshakes_per_sec,
            shared.settings.rate_limits.handshakes_burst_per_prefix,
        )
    });
    if !prefix_bucket.allow_at(now_ms) {
        drop(prefix_buckets);
        let mut counters = shared
            .counters
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        counters.rate_limited_count += 1;
        return false;
    }
    drop(prefix_buckets);
    let mut handshakes = shared
        .handshakes_in_flight
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if *handshakes >= shared.settings.limits.max_handshakes_in_flight {
        let mut counters = shared
            .counters
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        counters.limit_exceeded_count += 1;
        return false;
    }
    *handshakes += 1;
    true
}

pub(super) fn release_handshake(shared: &SharedState) {
    let mut handshakes = shared
        .handshakes_in_flight
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    *handshakes = handshakes.saturating_sub(1);
}

pub(super) fn admit_session_slot(shared: &SharedState) -> bool {
    let mut sessions = shared
        .sessions_in_use
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if *sessions >= shared.settings.limits.max_sessions {
        drop(sessions);
        let mut counters = shared
            .counters
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        counters.limit_exceeded_count += 1;
        return false;
    }
    *sessions += 1;
    true
}

pub(super) fn release_session_slot(shared: &SharedState) {
    let mut sessions = shared
        .sessions_in_use
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    *sessions = sessions.saturating_sub(1);
}

pub(super) fn datagram_allowed(shared: &SharedState, len: usize, now_ms: u64) -> bool {
    if len > shared.settings.limits.max_datagram_size {
        let mut counters = shared
            .counters
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        counters.limit_exceeded_count += 1;
        return false;
    }
    let mut bucket = shared
        .datagram_bucket
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if !bucket.allow_at(now_ms) {
        drop(bucket);
        let mut counters = shared
            .counters
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        counters.rate_limited_count += 1;
        return false;
    }
    true
}

pub(super) fn admit_stream(shared: &SharedState, now_ms: u64) -> bool {
    let streams = shared
        .streams_in_use
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if *streams >= shared.settings.limits.max_streams_global {
        drop(streams);
        let mut counters = shared
            .counters
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        counters.limit_exceeded_count += 1;
        return false;
    }
    drop(streams);
    let mut bucket = shared
        .stream_bucket
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if !bucket.allow_at(now_ms) {
        drop(bucket);
        let mut counters = shared
            .counters
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        counters.rate_limited_count += 1;
        return false;
    }
    drop(bucket);
    let mut streams = shared
        .streams_in_use
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if *streams >= shared.settings.limits.max_streams_global {
        drop(streams);
        let mut counters = shared
            .counters
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        counters.limit_exceeded_count += 1;
        return false;
    }
    *streams += 1;
    true
}

pub(super) fn release_stream(shared: &SharedState) {
    let mut streams = shared
        .streams_in_use
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    *streams = streams.saturating_sub(1);
}
