use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::time::Duration;

use web_time::Instant;

use super::{
    Governor, PeerBucket, PeerKey, PeerRateLimiter, RateLimitDimension, RateLimitError, StreamKind,
    WasmLimits, WasmRateLimits,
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
            .map(|err| err.to_string())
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
            .map(|err| err.to_string())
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

    assert!(
        limiter
            .check(now, ipv4_a, RateLimitDimension::Handshake)
            .is_ok()
    );
    assert_eq!(
        limiter
            .check(now, ipv4_b, RateLimitDimension::Handshake)
            .err()
            .map(|err| err.to_string())
            .as_deref(),
        Some("E_RATE_LIMITED: handshakes rate limit reached"),
        "same IPv4 with another source port must share one bucket"
    );
    assert_eq!(
        limiter
            .check(now, mapped, RateLimitDimension::Handshake)
            .err()
            .map(|err| err.to_string())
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

    assert!(
        limiter
            .check(now, peer_a, RateLimitDimension::Handshake)
            .is_ok()
    );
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
    assert!(
        limiter
            .check_connection(now, 10, RateLimitDimension::StreamOpen)
            .is_ok()
    );

    limiter.release_connection(10, now + Duration::from_millis(1));
    assert_eq!(
        limiter
            .check_connection(
                now + Duration::from_millis(2),
                10,
                RateLimitDimension::DatagramIngress
            )
            .err()
            .map(|err| err.to_string())
            .as_deref(),
        Some("E_INTERNAL: missing peer ownership for datagramsIngress rate limiting")
    );

    limiter
        .attach_connection(10, peer, now + Duration::from_millis(2))
        .unwrap();
    limiter.acquire_session(10, 0).unwrap();
    limiter.clear();
    assert!(
        limiter.connection_owners.is_empty(),
        "clear must remove live ownership"
    );
    assert!(
        limiter.open_sessions.is_empty(),
        "clear must return occupied IP slots"
    );
    assert!(
        limiter.session_slots.is_empty(),
        "clear must remove connection session sets"
    );
    assert_eq!(limiter.snapshot().prefix_bucket_count, 0);
    assert_eq!(limiter.snapshot().bucket_count, 0);
    assert_eq!(
        limiter
            .check_connection(
                now + Duration::from_millis(3),
                10,
                RateLimitDimension::StreamOpen
            )
            .err()
            .map(|err| err.to_string())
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
    assert_eq!(
        (
            snapshot.handshakes_in_flight,
            snapshot.sessions_active,
            snapshot.streams_active_global,
            snapshot.queued_bytes_global
        ),
        (0, 0, 0, 0),
        "dropped reservations must return the budget to zero"
    );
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
    assert_eq!(
        governor
            .reserve_stream(7, 0, StreamKind::Bidi)
            .err()
            .map(|err| err.to_string())
            .as_deref(),
        Some("E_LIMIT_EXCEEDED: maxStreamsPerSessionBidi reached")
    );
    drop(bidi);
    let uni = governor
        .reserve_stream(7, 0, StreamKind::Uni)
        .expect("first uni within limit");
    assert_eq!(
        governor
            .reserve_stream(7, 0, StreamKind::Uni)
            .err()
            .map(|err| err.to_string())
            .as_deref(),
        Some("E_LIMIT_EXCEEDED: maxStreamsPerSessionUni reached")
    );
    let bidi = governor
        .reserve_stream(7, 0, StreamKind::Bidi)
        .expect("bidi beside uni");
    assert_eq!(
        governor
            .reserve_stream(8, 0, StreamKind::Bidi)
            .err()
            .map(|err| err.to_string())
            .as_deref(),
        Some("E_LIMIT_EXCEEDED: maxStreamsGlobal reached")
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
fn two_minimum_event_charges_exhaust_two_bytes_and_recover() {
    let governor = Governor::new(WasmLimits {
        max_queued_bytes_global: 2,
        max_queued_bytes_per_session: 2,
        max_queued_bytes_per_stream: 2,
        ..WasmLimits::default()
    })
    .expect("governor");

    let first = governor
        .reserve_event_bytes(1, 0, None, 1)
        .expect("first logical byte for datagram");
    let second = governor
        .reserve_event_bytes(1, 0, Some(7), 1)
        .expect("second logical byte for stream");
    assert_eq!(
        governor
            .reserve_event_bytes(1, 0, Some(8), 1)
            .err()
            .expect("third logical byte"),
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
            .map(|err| err.to_string())
            .as_deref(),
        Some("E_LIMIT_EXCEEDED: maxStreamsPerSessionBidi reached")
    );
    // Session B on the same connection is not held back by A's cap.
    let b_uni = governor.reserve_stream(conn, b, StreamKind::Uni).unwrap();
    assert_eq!(
        governor
            .reserve_stream(conn, b, StreamKind::Uni)
            .err()
            .map(|err| err.to_string())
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
            .map(|err| err.to_string())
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
    assert!(
        governor
            .reserve_stream(conn, session, StreamKind::Bidi)
            .is_err()
    );
    for _ in 0..30 {
        assert_eq!(
            governor
                .retry_reserve_stream(conn, session, StreamKind::Bidi)
                .err()
                .map(|err| err.to_string())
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
        assert!(
            Governor::new(limits)
                .err()
                .expect("timer overflow must be rejected")
                .contains("host timer range")
        );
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
    assert_eq!(
        governor.snapshot(1, Some(1)).queued_bytes_for_stream,
        1,
        "original owner must keep its byte"
    );
    assert_eq!(
        governor.snapshot(1, Some(2)).queued_bytes_for_stream,
        0,
        "failed transfer must refund the second owner"
    );

    assert!(governor.release_host_token(first));
    assert_eq!(
        governor.snapshot(1, None),
        super::GovernorSnapshot::default()
    );
}

#[test]
fn host_timer_limits_accept_equality_and_reject_overflow() {
    let max = i32::MAX as u64;
    let limits = WasmLimits {
        backpressure_timeout_ms: max,
        handshake_timeout_ms: max,
        idle_timeout_ms: max,
        ..WasmLimits::default()
    };
    assert_eq!(limits.validate(), Ok(()));
    for (field, invalid) in [
        (
            "backpressureTimeoutMs",
            WasmLimits {
                backpressure_timeout_ms: max + 1,
                ..limits.clone()
            },
        ),
        (
            "handshakeTimeoutMs",
            WasmLimits {
                handshake_timeout_ms: max + 1,
                ..limits.clone()
            },
        ),
        (
            "idleTimeoutMs",
            WasmLimits {
                idle_timeout_ms: max + 1,
                ..limits
            },
        ),
    ] {
        assert_eq!(
            invalid.validate(),
            Err(format!(
                "E_INTERNAL: {field} exceeds the supported host timer range"
            ))
        );
    }
}

#[test]
fn limits_validation_rejects_zeros_and_inconsistent_relationships() {
    assert!(
        WasmLimits {
            max_sessions: 0,
            ..WasmLimits::default()
        }
        .validate()
        .unwrap_err()
        .contains("maxSessions")
    );

    assert!(
        WasmLimits {
            backpressure_timeout_ms: 0,
            ..WasmLimits::default()
        }
        .validate()
        .unwrap_err()
        .contains("backpressureTimeoutMs")
    );

    assert!(
        WasmLimits {
            max_queued_bytes_per_stream: 8,
            max_queued_bytes_per_session: 4,
            ..WasmLimits::default()
        }
        .validate()
        .unwrap_err()
        .contains("maxQueuedBytesPerStream")
    );

    assert!(
        WasmLimits {
            max_queued_bytes_per_session: 8,
            max_queued_bytes_global: 4,
            max_queued_bytes_per_stream: 2,
            ..WasmLimits::default()
        }
        .validate()
        .unwrap_err()
        .contains("maxQueuedBytesPerSession")
    );

    assert!(
        WasmLimits {
            max_streams_per_session_bidi: 8,
            max_streams_per_session_uni: 1,
            max_streams_global: 4,
            ..WasmLimits::default()
        }
        .validate()
        .unwrap_err()
        .contains("maxStreamsPerSessionBidi")
    );

    assert!(
        WasmLimits {
            max_streams_per_session_bidi: 1,
            max_streams_per_session_uni: 8,
            max_streams_global: 4,
            ..WasmLimits::default()
        }
        .validate()
        .unwrap_err()
        .contains("maxStreamsPerSessionUni")
    );

    assert!(
        WasmLimits {
            handshake_timeout_ms: 20,
            idle_timeout_ms: 10,
            ..WasmLimits::default()
        }
        .validate()
        .unwrap_err()
        .contains("handshakeTimeoutMs")
    );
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
            .map(|err| err.to_string())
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
            .map(|err| err.to_string())
            .as_deref(),
        Some("E_LIMIT_EXCEEDED: maxStreamsPerSessionBidi reached")
    );
    assert!(
        per_session_only
            .reserve_stream(1, 0, StreamKind::Uni)
            .is_ok()
    );
    assert!(
        per_session_only
            .reserve_event_bytes(1, 0, Some(2), 1)
            .is_err()
    );
    assert!(per_session_only.reserve_event_bytes(1, 0, None, 1).is_ok());
}

#[test]
fn rate_limit_validation_rejects_handshake_and_datagram_burst_below_rate() {
    assert!(
        WasmRateLimits {
            handshakes_burst: 1,
            handshakes_per_sec: 2,
            ..WasmRateLimits::default()
        }
        .validate()
        .unwrap_err()
        .contains("handshakesBurst")
    );

    assert!(
        WasmRateLimits {
            datagrams_ingress_burst: 1,
            datagrams_ingress_per_sec: 2,
            ..WasmRateLimits::default()
        }
        .validate()
        .unwrap_err()
        .contains("datagramsIngressBurst")
    );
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
    assert!(
        limiter
            .check(now, v6_a, RateLimitDimension::Handshake)
            .is_ok()
    );
    assert!(
        limiter
            .check(now, v6_b, RateLimitDimension::Handshake)
            .is_ok()
    );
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
            .map(|err| err.to_string())
            .as_deref(),
        Some("E_RATE_LIMITED: peer rate limit bucket capacity reached")
    );
    assert_eq!(limiter.snapshot().rate_limited_datagram_ingress_count, 1);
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
        assert!(
            limiter
                .check(at, distinct_source(i), RateLimitDimension::Handshake)
                .is_ok()
        );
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
    assert!(
        limiter
            .check(
                after_ttl,
                distinct_source(cap),
                RateLimitDimension::Handshake
            )
            .is_ok()
    );
    assert_eq!(limiter.snapshot().bucket_count, 1);
    assert_eq!(limiter.snapshot().prefix_bucket_count, 1);
    assert_eq!(
        limiter.eviction_visits,
        2 * cap as usize,
        "one pass per table"
    );
}

/// A connection refused because the prefix table is full of owned prefixes
/// is never recorded, so nothing would release a per-IP bucket it pinned.
#[test]
fn an_attach_refused_for_prefix_capacity_pins_no_peer_bucket() {
    let now = Instant::now();
    let mut limiter = lru_limiter();
    let cap = limiter.max_buckets as u32;
    for i in 0..cap {
        let mut owned = PeerBucket::new_aggregate(now, &WasmRateLimits::default());
        owned.owner_count = 1;
        let prefix = PeerKey::from_socket_addr(distinct_source(i)).aggregate();
        limiter.prefix_buckets.insert(prefix, owned);
    }
    let source = distinct_source(cap);
    assert_eq!(
        limiter.attach_connection(1, source, now),
        Err(RateLimitError::PrefixBucketCapacity)
    );
    assert!(!limiter.connection_owners.contains_key(&1));
    let peer = PeerKey::from_socket_addr(source);
    assert_eq!(
        limiter.buckets.get(&peer).map(|b| b.owner_count),
        Some(0),
        "the refused attach left its peer bucket pinned"
    );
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
        assert!(
            limiter
                .check(at, distinct_source(i), RateLimitDimension::Handshake)
                .is_ok()
        );
    }
    let later = now + Duration::from_millis(10);
    for extra in 0..10 {
        assert!(
            limiter
                .check(
                    later,
                    distinct_source(cap + extra),
                    RateLimitDimension::Handshake
                )
                .is_ok()
        );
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
    assert!(
        limiter
            .check(now, stay, RateLimitDimension::Handshake)
            .is_err()
    );
    // Even long after the idle TTL, a check below capacity scans nothing.
    let much_later = now + Duration::from_secs(3600);
    assert!(
        limiter
            .check(much_later, stay, RateLimitDimension::Handshake)
            .is_ok()
    );
    assert!(
        limiter
            .check(much_later, stay, RateLimitDimension::Handshake)
            .is_err()
    );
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
    assert_eq!(allowed, 16);

    let snapshot = limiter.snapshot();
    assert_eq!(snapshot.rate_limited_by_prefix_count, 184);
    assert_eq!(snapshot.rate_limited_handshake_count, 200 - allowed as u64);
    // One aggregate bucket covered every one of those addresses.
    assert_eq!(snapshot.prefix_bucket_count, 1);

    // A neighbouring /24 is unaffected: aggregation must not become a
    // global limit.
    let neighbour = SocketAddr::from((Ipv4Addr::new(198, 51, 101, 1), 443));
    assert!(
        limiter
            .check(now, neighbour, RateLimitDimension::Handshake)
            .is_ok()
    );
    assert_eq!(limiter.snapshot().prefix_bucket_count, 2);

    // The rejection names the prefix so operators can tell the two apart.
    let same_block = SocketAddr::from((Ipv4Addr::new(198, 51, 100, 250), 443));
    let err = limiter
        .check(now, same_block, RateLimitDimension::Handshake)
        .expect_err("prefix exhausted")
        .to_string();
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
    let mut limiter = PeerRateLimiter::new(limits, &WasmLimits::default()).expect("rate limiter");

    // Drain the /24 aggregate (burst 1 * 8) using eight distinct addresses.
    for i in 0..8u8 {
        let peer = SocketAddr::from((Ipv4Addr::new(192, 0, 2, i), 443));
        assert!(
            limiter
                .check(now, peer, RateLimitDimension::Handshake)
                .is_ok()
        );
    }
    let blocked = SocketAddr::from((Ipv4Addr::new(192, 0, 2, 100), 443));
    assert!(
        limiter
            .check(now, blocked, RateLimitDimension::Handshake)
            .is_err()
    );

    // The rejected request must not have spent the fresh per-IP token: once
    // the aggregate refills, that address gets its full per-IP burst.
    // One prefix token at 125ms, but a spent address token would require 1s.
    assert!(
        limiter
            .check(
                now + Duration::from_millis(124),
                blocked,
                RateLimitDimension::Handshake
            )
            .is_err(),
        "prefix token must not refill early"
    );
    let later = now + Duration::from_millis(125);
    assert!(
        limiter
            .check(later, blocked, RateLimitDimension::Handshake)
            .is_ok()
    );

    // Aggregation is per dimension: draining handshakes leaves datagram
    // ingress for the same block untouched.
    let peer = SocketAddr::from((Ipv4Addr::new(192, 0, 2, 1), 443));
    assert!(
        limiter
            .check(later, peer, RateLimitDimension::DatagramIngress)
            .is_ok()
    );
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
    let a = PeerKey::from_socket_addr(peer_a);
    let b = PeerKey::from_socket_addr(peer_b);
    assert_eq!(limiter.buckets[&a].owner_count, 0);
    assert_eq!(limiter.buckets[&b].owner_count, 1);
    assert_eq!(limiter.connection_owners.get(&1), Some(&b));
    assert!(
        limiter
            .check_connection(now, 1, RateLimitDimension::Handshake)
            .is_ok()
    );
    assert!(
        limiter
            .check_connection(now, 1, RateLimitDimension::StreamOpen)
            .is_ok()
    );
    assert!(
        limiter
            .check_connection(now, 1, RateLimitDimension::DatagramIngress)
            .is_ok()
    );
}

#[test]
fn transfer_to_host_rejects_and_releases_a_non_queued_reservation() {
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
    assert_eq!(
        governor.snapshot(0, None).handshakes_in_flight,
        0,
        "a refused transfer must release the reservation"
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

#[test]
fn token_bucket_refill_ignores_sub_quantum_elapsed_interval() {
    let t0 = Instant::now();
    let cfg = super::TokenBucketConfig {
        rate_per_sec: 1,
        burst: 2,
    };
    let mut bucket = super::rate_bucket::TokenBucketState::new(t0, cfg);
    bucket.spend();
    let before = bucket.tokens_fp;
    // 1 nanosecond at 1 token/sec produces refill_fp == 0 and leaves state unchanged.
    bucket.refill(t0 + Duration::from_nanos(1), cfg);
    assert_eq!(bucket.tokens_fp, before);
    assert_eq!(bucket.last_refill, t0);
    bucket.refill(t0 + Duration::from_micros(1), cfg);
    assert_eq!(bucket.tokens_fp, before + 1);
}

fn session_cap_limiter(burst: u32) -> PeerRateLimiter {
    PeerRateLimiter::new(
        WasmRateLimits {
            handshakes_per_sec: 1,
            handshakes_burst: burst,
            ..WasmRateLimits::default()
        },
        &WasmLimits::default(),
    )
    .expect("rate limiter")
}

#[test]
fn open_sessions_per_ip_are_capped_at_handshakes_burst() {
    let now = Instant::now();
    let mut limiter = session_cap_limiter(2);
    let a = SocketAddr::from((Ipv4Addr::new(192, 0, 2, 1), 4000));
    let a_other_port = SocketAddr::from((Ipv4Addr::new(192, 0, 2, 1), 4001));
    limiter.attach_connection(1, a, now).expect("attach");
    limiter
        .attach_connection(2, a_other_port, now)
        .expect("attach");

    assert_eq!(limiter.acquire_session(1, 0), Ok(()));
    // A second session on the same connection counts too, as on native.
    assert_eq!(limiter.acquire_session(1, 4), Ok(()));
    assert_eq!(
        limiter.acquire_session(2, 0).map_err(|err| err.to_string()),
        Err("E_RATE_LIMITED: open sessions per IP limit reached".to_string())
    );
    assert_eq!(limiter.snapshot().rate_limited_handshake_count, 1);

    limiter.release_session(1, 4);
    assert_eq!(
        limiter.session_slots[&1],
        std::collections::HashSet::from([0])
    );
    assert_eq!(limiter.acquire_session(2, 0), Ok(()));
    assert_eq!(
        limiter.open_sessions.get(&PeerKey::from_socket_addr(a)),
        Some(&2)
    );
}

#[test]
fn session_slot_is_released_once_and_reacquire_is_idempotent() {
    let now = Instant::now();
    let mut limiter = session_cap_limiter(2);
    let a = SocketAddr::from((Ipv4Addr::new(192, 0, 2, 1), 4000));
    limiter.attach_connection(1, a, now).expect("attach");
    limiter.attach_connection(2, a, now).expect("attach");

    assert_eq!(limiter.acquire_session(1, 0), Ok(()));
    assert_eq!(limiter.acquire_session(1, 0), Ok(()));
    assert_eq!(limiter.acquire_session(2, 0), Ok(()));
    limiter.release_session(1, 0);
    limiter.release_session(1, 0);
    limiter.release_session(1, 8);
    assert!(!limiter.session_slots.contains_key(&1));
    // Connection 2's slot survives the repeated releases on connection 1.
    assert_eq!(
        limiter.open_sessions.get(&PeerKey::from_socket_addr(a)),
        Some(&1)
    );
    assert_eq!(limiter.acquire_session(1, 0), Ok(()));
    assert!(limiter.acquire_session(1, 4).is_err());
}

#[test]
fn releasing_a_connection_frees_every_slot_it_still_holds() {
    let now = Instant::now();
    let mut limiter = session_cap_limiter(2);
    let a = SocketAddr::from((Ipv4Addr::new(192, 0, 2, 1), 4000));
    limiter.attach_connection(1, a, now).expect("attach");
    assert_eq!(limiter.acquire_session(1, 0), Ok(()));
    assert_eq!(limiter.acquire_session(1, 4), Ok(()));

    limiter.release_connection(1, now);
    assert!(limiter.open_sessions.is_empty());
    assert!(limiter.session_slots.is_empty());
    limiter.release_session(1, 0);

    limiter.attach_connection(2, a, now).expect("attach");
    assert_eq!(limiter.acquire_session(2, 0), Ok(()));
    assert_eq!(limiter.acquire_session(2, 4), Ok(()));
}

#[test]
fn open_session_caps_are_independent_per_ip() {
    let now = Instant::now();
    let mut limiter = session_cap_limiter(1);
    let a = SocketAddr::from((Ipv4Addr::new(192, 0, 2, 1), 4000));
    let b = SocketAddr::from((Ipv4Addr::new(192, 0, 2, 2), 4000));
    let a_mapped = SocketAddr::new(
        IpAddr::V6(Ipv4Addr::new(192, 0, 2, 1).to_ipv6_mapped()),
        4002,
    );
    limiter.attach_connection(1, a, now).expect("attach");
    limiter.attach_connection(2, b, now).expect("attach");
    limiter.attach_connection(3, a_mapped, now).expect("attach");

    assert_eq!(limiter.acquire_session(1, 0), Ok(()));
    assert_eq!(limiter.acquire_session(2, 0), Ok(()));
    // The IPv4-mapped form of `a` is the same peer.
    assert!(limiter.acquire_session(3, 0).is_err());
    assert_eq!(
        limiter.acquire_session(9, 0).map_err(|err| err.to_string()),
        Err("E_INTERNAL: missing peer ownership for session limiting".to_string())
    );
}

#[test]
fn reattaching_a_connection_id_drops_the_old_owners_slots() {
    let now = Instant::now();
    let mut limiter = session_cap_limiter(1);
    let a = SocketAddr::from((Ipv4Addr::new(192, 0, 2, 1), 4000));
    let b = SocketAddr::from((Ipv4Addr::new(192, 0, 2, 2), 4000));
    limiter.attach_connection(1, a, now).expect("attach");
    assert_eq!(limiter.acquire_session(1, 0), Ok(()));
    limiter.attach_connection(1, b, now).expect("attach");
    assert!(limiter.open_sessions.is_empty());
    limiter.attach_connection(2, a, now).expect("attach");
    assert_eq!(limiter.acquire_session(2, 0), Ok(()));
}

#[test]
fn transport_buffer_drops_are_a_share_of_the_dropped_total() {
    let governor = Governor::new(WasmLimits::default()).unwrap();
    governor.count_datagram_dropped();
    governor.count_datagrams_dropped_transport_buffer(364);
    governor.count_datagrams_dropped_transport_buffer(0);
    let snapshot = governor.snapshot(0, None);
    assert_eq!(snapshot.datagrams_dropped_transport_buffer_count, 364);
    assert_eq!(snapshot.datagrams_dropped_count, 365);
}

#[test]
fn queued_byte_release_preserves_partial_balance_and_removes_only_the_finished_owner() {
    use super::GovernorInner;
    use std::collections::HashMap;
    let mut balances = HashMap::from([(1, 13usize), (2, 19)]);
    GovernorInner::decrement_bytes_map(&mut balances, 1, 5);
    assert_eq!(balances, HashMap::from([(1, 8), (2, 19)]));
    GovernorInner::decrement_bytes_map(&mut balances, 1, 8);
    assert_eq!(balances, HashMap::from([(2, 19)]));
    GovernorInner::decrement_bytes_map(&mut balances, 1, 8);
    assert_eq!(balances, HashMap::from([(2, 19)]));
}

/// The text every refusal reports, and which ones the caller treats as the
/// peer's own doing.
#[test]
fn each_rate_limit_refusal_keeps_its_text() {
    use crate::governor::RateLimitError::*;
    let cases = [
        (
            MissingOwner(RateLimitDimension::StreamOpen),
            "E_INTERNAL: missing peer ownership for streamOpens rate limiting",
            false,
        ),
        (
            MissingSessionOwner,
            "E_INTERNAL: missing peer ownership for session limiting",
            false,
        ),
        (
            Limited(RateLimitDimension::DatagramIngress),
            "E_RATE_LIMITED: datagramsIngress rate limit reached",
            true,
        ),
        (
            PrefixLimited(RateLimitDimension::Handshake),
            "E_RATE_LIMITED: handshakes rate limit reached for the peer's network prefix",
            true,
        ),
        (
            BucketCapacity,
            "E_RATE_LIMITED: peer rate limit bucket capacity reached",
            true,
        ),
        (
            PrefixBucketCapacity,
            "E_RATE_LIMITED: peer prefix rate limit bucket capacity reached",
            true,
        ),
        (
            OpenSessions,
            "E_RATE_LIMITED: open sessions per IP limit reached",
            true,
        ),
    ];
    for (refusal, text, limited) in cases {
        assert_eq!(refusal.to_string(), text);
        assert_eq!(
            refusal.is_rate_limited(),
            limited,
            "is_rate_limited: {text}"
        );
    }
}

/// Every refusal text, recorded from `Display` before `message()` existed.
const RATE_LIMIT_TEXTS: [(RateLimitError, &str); 13] = {
    use RateLimitDimension::{DatagramIngress, Handshake, StreamOpen};
    [
        (
            RateLimitError::MissingOwner(Handshake),
            "E_INTERNAL: missing peer ownership for handshakes rate limiting",
        ),
        (
            RateLimitError::MissingOwner(StreamOpen),
            "E_INTERNAL: missing peer ownership for streamOpens rate limiting",
        ),
        (
            RateLimitError::MissingOwner(DatagramIngress),
            "E_INTERNAL: missing peer ownership for datagramsIngress rate limiting",
        ),
        (
            RateLimitError::MissingSessionOwner,
            "E_INTERNAL: missing peer ownership for session limiting",
        ),
        (
            RateLimitError::Limited(Handshake),
            "E_RATE_LIMITED: handshakes rate limit reached",
        ),
        (
            RateLimitError::Limited(StreamOpen),
            "E_RATE_LIMITED: streamOpens rate limit reached",
        ),
        (
            RateLimitError::Limited(DatagramIngress),
            "E_RATE_LIMITED: datagramsIngress rate limit reached",
        ),
        (
            RateLimitError::PrefixLimited(Handshake),
            "E_RATE_LIMITED: handshakes rate limit reached for the peer's network prefix",
        ),
        (
            RateLimitError::PrefixLimited(StreamOpen),
            "E_RATE_LIMITED: streamOpens rate limit reached for the peer's network prefix",
        ),
        (
            RateLimitError::PrefixLimited(DatagramIngress),
            "E_RATE_LIMITED: datagramsIngress rate limit reached for the peer's network prefix",
        ),
        (
            RateLimitError::BucketCapacity,
            "E_RATE_LIMITED: peer rate limit bucket capacity reached",
        ),
        (
            RateLimitError::PrefixBucketCapacity,
            "E_RATE_LIMITED: peer prefix rate limit bucket capacity reached",
        ),
        (
            RateLimitError::OpenSessions,
            "E_RATE_LIMITED: open sessions per IP limit reached",
        ),
    ]
};

#[test]
fn every_rate_limit_refusal_keeps_its_text() {
    for (error, text) in RATE_LIMIT_TEXTS {
        assert_eq!(error.message(), text, "{error:?} text changed");
        assert_eq!(error.to_string(), text, "{error:?} Display differs");
    }
}
