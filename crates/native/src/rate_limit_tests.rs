use super::*;
use std::sync::atomic::AtomicU32;

static TEST_COUNTER: AtomicU32 = AtomicU32::new(100);

fn unique_ip() -> IpAddr {
    let n = TEST_COUNTER.fetch_add(1, Ordering::SeqCst);
    IpAddr::V4(Ipv4Addr::new(
        100,
        ((n >> 16) & 0xFF) as u8,
        ((n >> 8) & 0xFF) as u8,
        (n & 0xFF) as u8,
    ))
}

#[test]
fn validate_refuses_a_rate_that_is_not_finite_and_non_negative() {
    assert!(RateLimits::default().validate().is_ok());
    for bad in [f64::NAN, f64::INFINITY, -1.0] {
        let limits = RateLimits {
            datagrams_per_sec: bad,
            ..RateLimits::default()
        };
        let error = limits.validate().expect_err("a bad rate was accepted");
        assert_eq!(
            error.to_string(),
            format!("E_INVALID_ARGUMENT: rateLimits.datagramsPerSec must be >= 0, got {bad}")
        );
    }
}

#[test]
fn test_ip_prefix_v4() {
    let ip: IpAddr = "192.168.1.42".parse().unwrap();
    assert_eq!(ip_prefix(ip), "192.168.1.0".parse::<IpAddr>().unwrap());
    let ip: IpAddr = "10.0.0.1".parse().unwrap();
    assert_eq!(ip_prefix(ip), "10.0.0.0".parse::<IpAddr>().unwrap());
}

#[test]
fn test_ip_prefix_v6() {
    let ip: IpAddr = "2001:db8:85a3::8a2e:370:7334".parse().unwrap();
    assert_eq!(ip_prefix(ip), "2001:db8:85a3::".parse::<IpAddr>().unwrap());
}

#[test]
fn test_per_ip_session_burst() {
    let limiter = RateLimiter::default();
    let ip = unique_ip();
    let limit = 3u64;
    for _ in 0..3 {
        assert!(limiter.try_acquire_per_ip_session(1, ip, limit));
    }
    assert!(!limiter.try_acquire_per_ip_session(1, ip, limit));
    limiter.release_per_ip_session(1, ip);
    assert!(limiter.try_acquire_per_ip_session(1, ip, limit));
}

#[test]
fn test_per_prefix_burst() {
    let limiter = RateLimiter::default();
    let base = (TEST_COUNTER.fetch_add(10, Ordering::SeqCst) & 0xFF) as u8;
    let ip1 = IpAddr::V4(Ipv4Addr::new(200, base, 0, 1));
    let ip2 = IpAddr::V4(Ipv4Addr::new(200, base, 0, 2));
    let ip3 = IpAddr::V4(Ipv4Addr::new(200, base, 0, 3));
    let ip_burst = 100u64;
    let prefix_burst = 2u64;
    assert!(limiter.try_acquire_per_ip_session_with_prefix(1, ip1, ip_burst, prefix_burst));
    assert!(limiter.try_acquire_per_ip_session_with_prefix(1, ip2, ip_burst, prefix_burst));
    assert!(!limiter.try_acquire_per_ip_session_with_prefix(1, ip3, ip_burst, prefix_burst));
}

#[test]
fn test_stream_token_bucket() {
    let limiter = RateLimiter::default();
    let ip = unique_ip();
    let rate = 0.0; // Test capacity independently of scheduler delays.
    let burst = 5.0;
    for _ in 0..5 {
        assert!(limiter.try_acquire_stream_open(1, ip, rate, burst));
    }
    assert!(!limiter.try_acquire_stream_open(1, ip, rate, burst));
}

#[test]
fn test_datagram_token_bucket() {
    let limiter = RateLimiter::default();
    let ip = unique_ip();
    // Deterministic test: no refill during assertions.
    let rate = 0.0;
    let burst = 10.0;
    for _ in 0..10 {
        assert!(limiter.try_acquire_datagram_ingress(1, ip, rate, burst));
    }
    assert!(!limiter.try_acquire_datagram_ingress(1, ip, rate, burst));
}

#[test]
fn test_different_ips_independent() {
    let limiter = RateLimiter::default();
    let ip_a = unique_ip();
    let ip_b = unique_ip();
    let limit = 2u64;
    assert!(limiter.try_acquire_per_ip_session(1, ip_a, limit));
    assert!(limiter.try_acquire_per_ip_session(1, ip_a, limit));
    assert!(!limiter.try_acquire_per_ip_session(1, ip_a, limit));
    assert!(limiter.try_acquire_per_ip_session(1, ip_b, limit));
}

// Two ServerHandles (distinct server_id) must not share per-IP budgets: a
// burst exhausting one server's limit for an IP must leave the other's
// budget for the same IP fully intact (no cross-server DoS amplification).
#[test]
fn test_per_server_isolation() {
    let limiter = RateLimiter::default();
    let ip = unique_ip();
    let limit = 2u64;
    let server_a = 7000;
    let server_b = 7001;
    // Exhaust server A's per-IP session budget for this IP.
    assert!(limiter.try_acquire_per_ip_session(server_a, ip, limit));
    assert!(limiter.try_acquire_per_ip_session(server_a, ip, limit));
    assert!(!limiter.try_acquire_per_ip_session(server_a, ip, limit));
    // Server B's budget for the same IP is untouched.
    assert!(limiter.try_acquire_per_ip_session(server_b, ip, limit));
    assert!(limiter.try_acquire_per_ip_session(server_b, ip, limit));
    assert!(!limiter.try_acquire_per_ip_session(server_b, ip, limit));

    // Token buckets are likewise isolated.
    let rate = 0.0;
    let burst = 1.0;
    assert!(limiter.try_acquire_stream_open(server_a, ip, rate, burst));
    assert!(!limiter.try_acquire_stream_open(server_a, ip, rate, burst));
    assert!(limiter.try_acquire_stream_open(server_b, ip, rate, burst));
}

// Malformed rates and bursts are refused rather than replaced by defaults:
// NaN would hard-block all traffic and Infinity would disable the limiter.
#[test]
fn test_cleanup_removes_zero_sessions() {
    let limiter = RateLimiter::default();
    let ip = unique_ip();
    let limit = 5u64;
    assert!(limiter.try_acquire_per_ip_session(1, ip, limit));
    limiter.release_per_ip_session(1, ip);
    limiter.cleanup_stale_entries(f64::MAX);
    assert!(!limiter.per_ip.contains_key(&(1, ip)));
}

#[test]
fn test_handshake_token_bucket() {
    let limiter = RateLimiter::default();
    let ip = unique_ip();
    let rate = 0.0; // Refill is tested separately.
    let burst = 3.0;
    for _ in 0..3 {
        assert!(limiter.try_acquire_handshake(1, ip, rate, burst));
    }
    assert!(!limiter.try_acquire_handshake(1, ip, rate, burst));
}

#[test]
fn test_handshake_token_bucket_refill() {
    let limiter = RateLimiter::default();
    let ip = unique_ip();
    let rate = 1000.0;
    let burst = 1.0;
    let sid = 9110;
    assert!(limiter.try_acquire_handshake(sid, ip, rate, burst));
    // At 1000/s even 1 ms of preemption can replenish the token. Set the
    // refill origin explicitly instead of racing the scheduler.
    let set_origin = |time| {
        let entry = limiter.handshakes.map.get(&(sid, ip)).unwrap();
        entry.0.lock().unwrap().1 = time;
    };
    set_origin(Instant::now() + std::time::Duration::from_secs(60));
    assert!(!limiter.try_acquire_handshake(sid, ip, rate, burst));
    set_origin(Instant::now() - std::time::Duration::from_millis(5));
    assert!(limiter.try_acquire_handshake(sid, ip, rate, burst));
    limiter.cleanup_server_entries(sid);
}

#[test]
fn test_cleanup_server_entries_removes_all() {
    let limiter = RateLimiter::default();
    let ip = unique_ip();
    let sid_a: u64 = 9000;
    let sid_b: u64 = 9001;

    // Populate all 5 maps for server 9000.
    assert!(limiter.try_acquire_per_ip_session(sid_a, ip, 100));
    assert!(limiter.try_acquire_handshake(sid_a, ip, 10.0, 10.0));
    assert!(limiter.try_acquire_stream_open(sid_a, ip, 10.0, 10.0));
    assert!(limiter.try_acquire_datagram_ingress(sid_a, ip, 10.0, 10.0));

    // Populate server 9001 to prove isolation.
    assert!(limiter.try_acquire_per_ip_session(sid_b, ip, 100));

    // Cleanup server 9000.
    limiter.cleanup_server_entries(sid_a);

    // All 9000 entries must be gone.
    assert!(!limiter.per_ip.contains_key(&(sid_a, ip)));
    let prefix = ip_prefix(ip);
    assert!(!limiter.per_prefix.contains_key(&(sid_a, prefix)));
    assert!(!limiter.handshakes.map.contains_key(&(sid_a, ip)));
    assert!(!limiter.streams.map.contains_key(&(sid_a, ip)));
    assert!(!limiter.datagrams.map.contains_key(&(sid_a, ip)));

    // 9001 entry must still be present.
    assert!(limiter.per_ip.contains_key(&(sid_b, ip)));
}

fn v6(s: &str) -> IpAddr {
    s.parse().unwrap()
}

#[test]
fn test_v6_same_slash64_shares_one_bucket() {
    let limiter = RateLimiter::default();
    let sid = 9100;
    let a = v6("2001:db8:1:2::1");
    let b = v6("2001:db8:1:2:dead:beef:0:7");
    assert!(limiter.try_acquire_handshake(sid, a, 0.0, 2.0));
    assert!(limiter.try_acquire_handshake(sid, b, 0.0, 2.0));
    // Both addresses drew from one two-token bucket.
    assert!(!limiter.try_acquire_handshake(sid, a, 0.0, 2.0));
    assert!(!limiter.try_acquire_handshake(sid, b, 0.0, 2.0));
    assert_eq!(limiter.handshakes.owner_count(sid), 1);
    for t in [&limiter.handshakes, &limiter.streams, &limiter.datagrams] {
        t.remove_server(sid);
    }
}

#[test]
fn test_v6_different_slash64_are_separate_buckets() {
    let limiter = RateLimiter::default();
    let sid = 9101;
    let a = v6("2001:db8:1:2::1");
    let b = v6("2001:db8:1:3::1");
    assert!(limiter.try_acquire_stream_open(sid, a, 0.0, 1.0));
    assert!(!limiter.try_acquire_stream_open(sid, a, 0.0, 1.0));
    assert!(limiter.try_acquire_stream_open(sid, b, 0.0, 1.0));
    assert_eq!(limiter.streams.owner_count(sid), 2);
    limiter.streams.remove_server(sid);
}

#[test]
fn test_v4_buckets_are_per_address() {
    let limiter = RateLimiter::default();
    let sid = 9102;
    let a: IpAddr = "198.51.100.1".parse().unwrap();
    let b: IpAddr = "198.51.100.2".parse().unwrap();
    assert!(limiter.try_acquire_datagram_ingress(sid, a, 0.0, 1.0));
    assert!(!limiter.try_acquire_datagram_ingress(sid, a, 0.0, 1.0));
    assert!(limiter.try_acquire_datagram_ingress(sid, b, 0.0, 1.0));
    limiter.datagrams.remove_server(sid);
}

#[test]
fn test_v4_mapped_v6_is_the_v4_address() {
    let limiter = RateLimiter::default();
    let sid = 9103;
    let plain: IpAddr = "198.51.100.9".parse().unwrap();
    let mapped = v6("::ffff:198.51.100.9");
    assert!(limiter.try_acquire_handshake(sid, plain, 0.0, 1.0));
    assert!(!limiter.try_acquire_handshake(sid, mapped, 0.0, 1.0));
    assert_eq!(limiter.handshakes.owner_count(sid), 1);
    // A different mapped address in the same /24 is still its own bucket.
    assert!(limiter.try_acquire_handshake(sid, v6("::ffff:198.51.100.10"), 0.0, 1.0));
    assert_eq!(ip_prefix(mapped), "198.51.100.0".parse::<IpAddr>().unwrap());
    // Session counters treat mapped and plain as one peer too.
    assert!(limiter.try_acquire_per_ip_session(sid, plain, 1));
    assert!(!limiter.try_acquire_per_ip_session(sid, mapped, 1));
    limiter.release_per_ip_session(sid, mapped);
    assert!(limiter.try_acquire_per_ip_session(sid, plain, 1));
    limiter.release_per_ip_session(sid, plain);
    limiter.cleanup_server_entries(sid);
}

#[test]
fn test_table_at_cap_routes_new_keys_to_one_overflow_bucket() {
    let table = BucketTable::with_cap(4);
    let sid = 9104;
    let ips: Vec<IpAddr> = (1..=4)
        .map(|n| format!("203.0.113.{n}").parse().unwrap())
        .collect();
    for ip in &ips {
        assert!(table.try_acquire(sid, *ip, 0.0, 3.0));
    }
    assert_eq!(table.map.len(), 4);
    // Fresh keys beyond the cap share one 3-token overflow bucket.
    let strangers: Vec<IpAddr> = (10..20)
        .map(|n| format!("203.0.113.{n}").parse().unwrap())
        .collect();
    let admitted = strangers
        .iter()
        .filter(|ip| table.try_acquire(sid, **ip, 0.0, 3.0))
        .count();
    assert_eq!(admitted, 3);
    assert_eq!(table.map.len(), 4, "map must not grow past the cap");
    assert_eq!(table.overflow.len(), 1);
    assert_eq!(table.overflow_hits.load(Ordering::Relaxed), 10);
    // An existing peer keeps its own bucket while the overflow is empty.
    assert!(table.try_acquire(sid, ips[0], 0.0, 3.0));
    // Another server's overflow is independent.
    let other = 9105;
    assert!(table.try_acquire(other, strangers[0], 0.0, 3.0));
    assert_eq!(table.overflow.len(), 2);
    table.remove_server(sid);
    assert_eq!(table.owner_count(sid), 0);
    assert!(!table.overflow.contains_key(&sid));
    assert!(table.overflow.contains_key(&other));
}

#[test]
fn test_real_cap_constant_bounds_a_table() {
    assert_eq!(MAX_BUCKETS_PER_TABLE, 65_536);
    let table = BucketTable::new();
    let sid = 9106;
    for n in 0..(MAX_BUCKETS_PER_TABLE as u32 + 50) {
        let ip = IpAddr::V4(Ipv4Addr::from(0x0a00_0000 + n));
        table.try_acquire(sid, ip, 0.0, 1.0);
    }
    assert_eq!(table.map.len(), MAX_BUCKETS_PER_TABLE);
    assert_eq!(table.overflow.len(), 1);
}

#[test]
fn test_sweep_evicts_idle_buckets_and_overflow() {
    let table = BucketTable::with_cap(1);
    let sid = 9107;
    assert!(table.try_acquire(sid, "192.0.2.1".parse().unwrap(), 0.0, 1.0));
    assert!(table.try_acquire(sid, "192.0.2.2".parse().unwrap(), 0.0, 1.0));
    assert_eq!(table.owner_count(sid), 2);
    table.sweep(Instant::now(), 300.0);
    assert_eq!(table.owner_count(sid), 2, "fresh entries survive");
    table.sweep(Instant::now() + std::time::Duration::from_secs(301), 300.0);
    assert_eq!(table.owner_count(sid), 0);
}

#[test]
fn test_cleanup_server_entries_removes_prefix_keyed_and_overflow() {
    let limiter = RateLimiter::default();
    let sid = 9108;
    let ip = v6("2001:db8:9:9::5");
    assert!(limiter.try_acquire_handshake(sid, ip, 1.0, 1.0));
    assert!(limiter.try_acquire_stream_open(sid, ip, 1.0, 1.0));
    assert!(limiter.try_acquire_datagram_ingress(sid, ip, 1.0, 1.0));
    limiter.handshakes.overflow.insert(
        sid,
        (std::sync::Mutex::new((1.0, Instant::now())), 1.0, 1.0),
    );
    assert_eq!(limiter.owner_entry_count(sid), 4);
    limiter.cleanup_server_entries(sid);
    assert_eq!(limiter.owner_entry_count(sid), 0);
}

#[test]
fn test_zero_burst_admits_nothing_in_both_limiters() {
    let limiter = RateLimiter::default();
    let sid = 9109;
    let ip: IpAddr = "192.0.2.77".parse().unwrap();
    assert!(!limiter.try_acquire_handshake(sid, ip, 20.0, 0.0));
    assert!(!limiter.try_acquire_per_ip_session_with_prefix(sid, ip, 0, 100));
    assert!(!limiter.try_acquire_per_ip_session_with_prefix(sid, ip, 40, 0));
    // Nothing was left counted by the refused attempts.
    assert!(limiter.try_acquire_per_ip_session_with_prefix(sid, ip, 1, 1));
    limiter.release_per_ip_session(sid, ip);
    limiter.cleanup_server_entries(sid);
}

#[test]
fn zero_ip_burst_refuses_without_allocating_session_keys() {
    let limiter = RateLimiter::default();
    let owner = 0xfe10_0002;
    let ip: IpAddr = "198.51.100.41".parse().unwrap();
    let prefix: IpAddr = "198.51.100.0".parse().unwrap();
    assert!(!limiter.try_acquire_per_ip_session_with_prefix(owner, ip, 0, 100));
    assert!(
        !limiter.per_ip.contains_key(&(owner, ip)),
        "zero IP cap retained an address key"
    );
    assert!(!limiter.per_prefix.contains_key(&(owner, prefix)));
    assert!(limiter.try_acquire_per_ip_session_with_prefix(owner, ip, 1, 1));
    limiter.release_per_ip_session(owner, ip);
}

#[test]
fn zero_prefix_burst_refuses_without_allocating_session_keys() {
    let limiter = RateLimiter::default();
    let owner = 0xfe10_0003;
    let ip: IpAddr = "2001:db8:5:6:7::42".parse().unwrap();
    let prefix: IpAddr = "2001:db8:5:6::".parse().unwrap();
    assert!(!limiter.try_acquire_per_ip_session_with_prefix(owner, ip, 40, 0));
    assert!(
        !limiter.per_prefix.contains_key(&(owner, prefix)),
        "zero prefix cap retained a subnet key"
    );
    assert!(!limiter.per_ip.contains_key(&(owner, ip)));
    assert!(limiter.try_acquire_per_ip_session_with_prefix(owner, ip, 1, 1));
    limiter.release_per_ip_session(owner, ip);
}

/// Concurrent first arrivals must agree on one primary slot. A miss for
/// the same key cannot draw a second token from the overflow bucket.
fn check_concurrent_first_arrivals(same_peer: bool) {
    const WORKERS: usize = 8;
    let barrier = std::sync::Barrier::new(WORKERS);
    let rounds: Vec<_> = (0..100)
        .map(|_| (BucketTable::with_cap(1), AtomicU32::new(0)))
        .collect();
    std::thread::scope(|scope| {
        for worker in 0..WORKERS {
            let rounds = &rounds;
            let barrier = &barrier;
            scope.spawn(move || {
                let last = if same_peer { 1 } else { worker as u8 + 1 };
                let ip = IpAddr::V4(Ipv4Addr::new(192, 0, 2, last));
                for (table, granted) in rounds {
                    barrier.wait();
                    if table.try_acquire(9001, ip, 0.0, 1.0) {
                        granted.fetch_add(1, Ordering::Relaxed);
                    }
                }
            });
        }
    });
    let overflow = usize::from(!same_peer);
    for (round, (table, granted)) in rounds.into_iter().enumerate() {
        assert_eq!(table.map.len(), 1, "primary occupancy in round {round}");
        assert_eq!(table.overflow.len(), overflow, "overflow in round {round}");
        assert_eq!(
            granted.into_inner(),
            1 + overflow as u32,
            "one token per bucket in round {round}"
        );
    }
}

#[test]
fn concurrent_distinct_keys_cannot_exceed_the_primary_cap() {
    check_concurrent_first_arrivals(false);
}

#[test]
fn concurrent_same_key_cannot_gain_an_overflow_token() {
    check_concurrent_first_arrivals(true);
}

#[test]
fn zero_primary_capacity_keeps_one_overflow_bucket_per_server() {
    let table = BucketTable::with_cap(0);
    let a = IpAddr::V4(Ipv4Addr::new(192, 0, 2, 1));
    let b = IpAddr::V4(Ipv4Addr::new(192, 0, 2, 2));
    assert!(table.try_acquire(1, a, 0.0, 1.0));
    assert!(!table.try_acquire(1, b, 0.0, 1.0));
    assert!(table.try_acquire(2, b, 0.0, 1.0));
    assert!(!table.try_acquire(2, a, 0.0, 1.0));
    assert!(table.map.is_empty());
    assert_eq!(table.overflow.len(), 2);
    assert_eq!(table.overflow_hits.load(Ordering::Relaxed), 4);
}

#[test]
fn last_release_reclaims_both_session_keys_without_discarding_live_counts() {
    let limiter = RateLimiter::default();
    let ip = unique_ip();
    let prefix = ip_prefix(ip);
    let server = 0xfe10_0001;
    for _ in 0..2 {
        assert!(limiter.try_acquire_per_ip_session_with_prefix(server, ip, 2, 2));
    }
    limiter.release_per_ip_session(server, ip);
    assert_eq!(
        limiter
            .per_ip
            .get(&(server, ip))
            .unwrap()
            .load(Ordering::SeqCst),
        1
    );
    assert_eq!(
        limiter
            .per_prefix
            .get(&(server, prefix))
            .unwrap()
            .load(Ordering::SeqCst),
        1
    );
    limiter.release_per_ip_session(server, ip);
    assert!(!limiter.per_ip.contains_key(&(server, ip)));
    assert!(!limiter.per_prefix.contains_key(&(server, prefix)));
}

#[cfg(miri)]
#[test]
fn miri_table_crosses_capacity() {
    assert_eq!(MAX_BUCKETS_PER_TABLE, 65_536);
    let table = BucketTable::with_cap(16);
    for n in 0..66_u32 {
        let ip = IpAddr::V4(Ipv4Addr::from(0x0a00_0000 + n));
        table.try_acquire(9106, ip, 0.0, 1.0);
    }
    assert_eq!(table.map.len(), 16);
    assert_eq!(table.overflow.len(), 1);
}
