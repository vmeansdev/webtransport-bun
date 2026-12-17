//! Rate-limiter token acquisition, session caps, and cleanup entry points.

use super::*;

pub fn try_acquire_per_ip_session_with_prefix(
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

    let ip_ok = PER_IP_SESSIONS
        .entry((server_id, peer_ip))
        .or_insert_with(|| AtomicU64::new(0))
        .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |n| {
            if n < burst {
                Some(n + 1)
            } else {
                None
            }
        })
        .is_ok();
    if !ip_ok {
        return false;
    }

    let prefix_ok = PER_PREFIX_SESSIONS
        .entry((server_id, prefix))
        .or_insert_with(|| AtomicU64::new(0))
        .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |n| {
            if n < prefix_burst {
                Some(n + 1)
            } else {
                None
            }
        })
        .is_ok();
    if !prefix_ok {
        release_per_ip_session_inner(server_id, peer_ip);
        return false;
    }
    true
}

pub(super) fn release_per_ip_session_inner(server_id: u64, peer_ip: IpAddr) {
    let peer_ip = peer_ip.to_canonical();
    let key = (server_id, peer_ip);
    if let Some(entry) = PER_IP_SESSIONS.get(&key) {
        let prev = entry
            .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |n| {
                Some(n.saturating_sub(1))
            })
            .unwrap_or(0);
        if prev <= 1 {
            drop(entry);
            // Only remove if still zero: a concurrent acquire may have
            // incremented between the decrement above and here — removing then
            // would drop a live counter (undercount = permissive limit).
            PER_IP_SESSIONS.remove_if(&key, |_, v| v.load(Ordering::SeqCst) == 0);
        }
    }
}

pub(super) fn release_per_prefix_session_inner(server_id: u64, prefix: IpAddr) {
    let key = (server_id, prefix);
    if let Some(entry) = PER_PREFIX_SESSIONS.get(&key) {
        let prev = entry
            .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |n| {
                Some(n.saturating_sub(1))
            })
            .unwrap_or(0);
        if prev <= 1 {
            drop(entry);
            PER_PREFIX_SESSIONS.remove_if(&key, |_, v| v.load(Ordering::SeqCst) == 0);
        }
    }
}

/// Release a session for this IP. Call when session closes.
pub fn release_per_ip_session(server_id: u64, peer_ip: IpAddr) {
    let prefix = ip_prefix(peer_ip);
    release_per_ip_session_inner(server_id, peer_ip);
    release_per_prefix_session_inner(server_id, prefix);
}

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

/// Try to acquire one token for opening a stream from this IP. Returns false if rate limited.
pub fn try_acquire_stream_open(server_id: u64, peer_ip: IpAddr, rate: f64, burst: f64) -> bool {
    STREAM_BUCKETS.try_acquire(server_id, peer_ip, rate, burst)
}

/// Try to acquire one token for datagram ingress from this IP. Returns false if rate limited.
pub fn try_acquire_datagram_ingress(
    server_id: u64,
    peer_ip: IpAddr,
    rate: f64,
    burst: f64,
) -> bool {
    DGRAM_BUCKETS.try_acquire(server_id, peer_ip, rate, burst)
}

/// Try to acquire one token for a handshake from this IP. Returns false if rate limited.
pub fn try_acquire_handshake(server_id: u64, peer_ip: IpAddr, rate: f64, burst: f64) -> bool {
    HANDSHAKE_BUCKETS.try_acquire(server_id, peer_ip, rate, burst)
}

/// Reset all rate limiter state. Only used for tests.
#[cfg(test)]
pub fn reset_all() {
    PER_IP_SESSIONS.clear();
    PER_PREFIX_SESSIONS.clear();
    HANDSHAKE_BUCKETS.clear();
    STREAM_BUCKETS.clear();
    DGRAM_BUCKETS.clear();
}

/// Remove stale entries from token buckets and zero-count session counters.
/// Call periodically (e.g. every 60s) to prevent unbounded memory growth.
pub fn cleanup_stale_entries(max_idle_secs: f64) {
    let now = Instant::now();
    HANDSHAKE_BUCKETS.sweep(now, max_idle_secs);
    STREAM_BUCKETS.sweep(now, max_idle_secs);
    DGRAM_BUCKETS.sweep(now, max_idle_secs);
    PER_IP_SESSIONS.retain(|_, v| v.load(Ordering::SeqCst) > 0);
    PER_PREFIX_SESSIONS.retain(|_, v| v.load(Ordering::SeqCst) > 0);
}

/// Remove **all** rate-limiter entries owned by `server_id`.
/// Call when a server is closed so no stale entries linger in global maps.
pub fn cleanup_server_entries(server_id: u64) {
    PER_IP_SESSIONS.retain(|k, _| k.0 != server_id);
    PER_PREFIX_SESSIONS.retain(|k, _| k.0 != server_id);
    HANDSHAKE_BUCKETS.remove_server(server_id);
    STREAM_BUCKETS.remove_server(server_id);
    DGRAM_BUCKETS.remove_server(server_id);
}

/// Count all rate-limit entries still owned by one server instance.
/// The count is diagnostic-only; cleanup remains the authoritative close path.
pub fn owner_entry_count(server_id: u64) -> usize {
    PER_IP_SESSIONS
        .iter()
        .filter(|entry| entry.key().0 == server_id)
        .count()
        + PER_PREFIX_SESSIONS
            .iter()
            .filter(|entry| entry.key().0 == server_id)
            .count()
        + HANDSHAKE_BUCKETS.owner_count(server_id)
        + STREAM_BUCKETS.owner_count(server_id)
        + DGRAM_BUCKETS.owner_count(server_id)
}
