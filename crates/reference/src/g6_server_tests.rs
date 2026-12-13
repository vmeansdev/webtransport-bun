use super::*;
use crate::g6_protocol::{
    action_every_nth_tick, class_for_tick, ticks_due_after, TickObservation, SNAPSHOT_DATAGRAMS,
    SNAPSHOT_PAYLOAD_BYTES,
};
use crate::g6_protocol::{
    observe_tick, G6ServerCorePlan, CLASS_ACTION, CLASS_MOVE, CLASS_RAID, CLASS_RAID_JOIN,
    CLASS_SNAPSHOT,
};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::path::PathBuf;
use std::time::Duration;

#[test]
fn protocol_plan_matches_the_registered_js_server_shape() {
    let plan = G6ServerCorePlan::registered();
    assert_eq!(plan.snapshot_payload_bytes, 1150);
    assert_eq!(plan.snapshot_datagrams, 3);
    assert_eq!(plan.snapshot_hz, 5);
    assert_eq!(plan.emitter_slice_hz, 50);
    assert_eq!(SNAPSHOT_PAYLOAD_BYTES, 1150);
    assert_eq!(SNAPSHOT_DATAGRAMS, 3);
}

#[test]
fn scheduler_due_counts_and_tick_classes_match_the_registered_client() {
    let interval = Duration::from_millis(250);
    assert_eq!(
        ticks_due_after(Duration::from_secs(120), interval, 0.0),
        480
    );
    assert_eq!(action_every_nth_tick(), 8);
    assert_eq!(class_for_tick(8, action_every_nth_tick()), CLASS_ACTION);
    assert_eq!(class_for_tick(9, action_every_nth_tick()), CLASS_MOVE);
}

#[test]
fn observe_tick_never_reports_negative_lag_or_future_intended_time() {
    let scheduled = tokio::time::Instant::now();
    let observed = scheduled + Duration::from_millis(503);
    // An early observation cannot produce a negative lag or a future timestamp.
    assert_eq!(
        observe_tick(observed, scheduled, 123, Duration::from_millis(250)),
        TickObservation {
            intended_ns: 123,
            lag_ns: 0,
            skipped_ticks: 0,
        }
    );
    let tick = observe_tick(
        scheduled,
        observed,
        4_503_000_000,
        Duration::from_millis(250),
    );
    assert_eq!(
        tick,
        TickObservation {
            intended_ns: 4_000_000_000,
            lag_ns: 503_000_000,
            skipped_ticks: 2,
        }
    );
}

#[test]
fn action_ack_counters_follow_send_outcome() {
    let mut counters = ServerCounters::default();
    record_action_ack(&mut counters, true);
    record_action_ack(&mut counters, false);
    assert_eq!(
        counters.emitter,
        EmitterCounters {
            snapshot_due: 0,
            snapshot_issued: 0,
            ack_due: 2,
            ack_issued: 1,
            raid_forwarded: 0,
            send_errors: 1,
        }
    );
}

#[test]
fn note_class_counts_registered_classes_and_rejects_unknown_values() {
    let mut counters = ServerCounters::default();
    assert!(note_class(&mut counters, CLASS_MOVE));
    assert!(note_class(&mut counters, CLASS_ACTION));
    assert!(note_class(&mut counters, CLASS_SNAPSHOT));
    assert!(note_class(&mut counters, CLASS_RAID));
    assert!(note_class(&mut counters, CLASS_RAID_JOIN));
    assert!(!note_class(&mut counters, 99));
    assert_eq!(counters.rx_move, 1);
    assert_eq!(counters.rx_action, 1);
    assert_eq!(counters.rx_snapshot, 1);
    assert_eq!(counters.rx_raid, 1);
    assert_eq!(counters.rx_raid_join, 1);
}

#[test]
fn immutable_due_accounting_books_the_full_registered_20x5_shape() {
    let plan = G6ServerCorePlan::registered();
    let mut counters = ServerCounters::default();
    let mut booked_slices = 0usize;

    book_snapshot_due_until(&mut counters, 20, &plan, &mut booked_slices, 250);
    assert_eq!(booked_slices, 250);
    assert_eq!(counters.emitter.snapshot_due, 1_500);

    book_snapshot_due_until(&mut counters, 20, &plan, &mut booked_slices, 250);
    assert_eq!(booked_slices, 250);
    assert_eq!(counters.emitter.snapshot_due, 1_500);
}

#[test]
fn parses_shared_server_settings_from_cli_flags() {
    let options = Options::parse_from([
        "--sessions".to_string(),
        "20".to_string(),
        "--cert-pem".to_string(),
        "cert.pem".to_string(),
        "--key-pem".to_string(),
        "key.pem".to_string(),
        "--ready-path".to_string(),
        "ready.json".to_string(),
        "--max-sessions".to_string(),
        "128".to_string(),
        "--max-handshakes-in-flight".to_string(),
        "64".to_string(),
        "--max-streams-per-session-bidi".to_string(),
        "300".to_string(),
        "--max-streams-per-session-uni".to_string(),
        "301".to_string(),
        "--max-streams-global".to_string(),
        "50001".to_string(),
        "--max-datagram-size".to_string(),
        "1300".to_string(),
        "--max-queued-bytes-per-session".to_string(),
        "4096".to_string(),
        "--max-queued-bytes-per-stream".to_string(),
        "2048".to_string(),
        "--idle-timeout-ms".to_string(),
        "12345".to_string(),
        "--handshakes-per-sec".to_string(),
        "90".to_string(),
        "--handshakes-burst".to_string(),
        "91".to_string(),
        "--handshakes-burst-per-prefix".to_string(),
        "92".to_string(),
        "--streams-per-sec".to_string(),
        "93".to_string(),
        "--streams-burst".to_string(),
        "94".to_string(),
        "--datagrams-per-sec".to_string(),
        "95".to_string(),
        "--datagrams-burst".to_string(),
        "96".to_string(),
    ])
    .expect("options");

    assert_eq!(options.server_settings.limits.max_sessions, 128);
    assert_eq!(options.server_settings.limits.max_handshakes_in_flight, 64);
    assert_eq!(
        options.server_settings.limits.max_streams_per_session_bidi,
        300
    );
    assert_eq!(
        options.server_settings.limits.max_streams_per_session_uni,
        301
    );
    assert_eq!(options.server_settings.limits.max_streams_global, 50_001);
    assert_eq!(options.server_settings.limits.max_datagram_size, 1300);
    assert_eq!(
        options.server_settings.limits.max_queued_bytes_per_session,
        4096
    );
    assert_eq!(
        options.server_settings.limits.max_queued_bytes_per_stream,
        2048
    );
    assert_eq!(options.server_settings.limits.idle_timeout_ms, 12_345);
    assert_eq!(options.server_settings.rate_limits.handshakes_per_sec, 90);
    assert_eq!(options.server_settings.rate_limits.handshakes_burst, 91);
    assert_eq!(
        options
            .server_settings
            .rate_limits
            .handshakes_burst_per_prefix,
        92
    );
    assert_eq!(options.server_settings.rate_limits.streams_per_sec, 93);
    assert_eq!(options.server_settings.rate_limits.streams_burst, 94);
    assert_eq!(options.server_settings.rate_limits.datagrams_per_sec, 95);
    assert_eq!(options.server_settings.rate_limits.datagrams_burst, 96);
    assert_eq!(options.ready_path, Some(PathBuf::from("ready.json")));
}

#[test]
fn publishes_atomic_source_owned_readiness_marker() {
    let marker = std::env::temp_dir().join(format!(
        "g6-server-ready-test-{}-{}.json",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock after epoch")
            .as_nanos()
    ));
    let temp = ready_marker_temp_path(&marker);

    // A staging failure must leave the published generation intact.
    std::fs::write(&marker, "previous").expect("old marker");
    std::fs::create_dir(&temp).expect("block staging path");
    let blocked = publish_ready_marker(&marker, 4_433);
    std::fs::remove_dir(&temp).expect("unblock staging path");
    assert!(blocked.is_err());
    assert_eq!(std::fs::read_to_string(&marker).unwrap(), "previous");

    // An in-place write could satisfy the final contents and cleanup checks,
    // but would change what an already-open reader observes.
    let mut previous = std::fs::File::open(&marker).expect("hold previous generation");
    publish_ready_marker(&marker, 4_433).expect("publish marker");
    let mut contents = String::new();
    std::io::Read::read_to_string(&mut previous, &mut contents).unwrap();
    assert_eq!(contents, "previous");
    drop(previous);

    assert_eq!(
        std::fs::read_to_string(&marker).expect("read marker"),
        "{\"schema\":\"g6-rust-server-ready/1\",\"port\":4433}\n"
    );
    assert!(!temp.exists());
    clear_ready_marker(&marker).expect("clear marker");
    assert!(!marker.exists());
}

#[test]
fn token_bucket_enforces_rate_and_burst() {
    let mut bucket = TokenBucket::new(2, 2);
    assert!(bucket.allow_at(0));
    assert!(bucket.allow_at(0));
    assert!(!bucket.allow_at(0));
    assert!(bucket.allow_at(500));
    assert!(!bucket.allow_at(500));
}

#[test]
fn handshake_and_session_admission_increment_refusal_counters() {
    let settings = ServerSettings {
        limits: LimitSettings {
            max_sessions: 0,
            max_handshakes_in_flight: 1,
            ..ServerSettings::for_sessions(20).limits
        },
        rate_limits: RateLimitSettings {
            handshakes_per_sec: 1,
            handshakes_burst: 1,
            ..ServerSettings::for_sessions(20).rate_limits
        },
    };
    let shared = SharedState::new(settings);
    let peer = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 4433);

    assert!(admit_handshake(&shared, 0, peer));
    assert!(!admit_handshake(&shared, 0, peer));
    release_handshake(&shared);
    assert!(admit_handshake(&shared, 1000, peer));
    release_handshake(&shared);
    assert!(!admit_session_slot(&shared));
    let counters = shared.counters.lock().unwrap().clone();
    assert_eq!(counters.rate_limited_count, 1);
    assert_eq!(counters.limit_exceeded_count, 1);
}

#[test]
fn datagram_limit_checks_increment_refusal_counters() {
    let settings = ServerSettings::for_sessions(20);
    let shared = SharedState::new(settings);
    assert!(!datagram_allowed(
        &shared,
        settings.limits.max_datagram_size + 1,
        0
    ));
    assert!(datagram_allowed(&shared, 64, 0));
    let counters = shared.counters.lock().unwrap().clone();
    assert_eq!(counters.limit_exceeded_count, 1);
}

#[test]
fn handshake_prefix_limit_is_enforced_per_registered_prefix() {
    let defaults = ServerSettings::for_sessions(20);
    let shared = SharedState::new(ServerSettings {
        limits: defaults.limits,
        rate_limits: RateLimitSettings {
            handshakes_per_sec: 10,
            handshakes_burst: 10,
            handshakes_burst_per_prefix: 1,
            ..defaults.rate_limits
        },
    });
    let prefix_a = SocketAddr::new(IpAddr::V4(Ipv4Addr::new(10, 0, 0, 1)), 4433);
    let same_prefix = SocketAddr::new(IpAddr::V4(Ipv4Addr::new(10, 0, 0, 200)), 4434);
    let other_prefix = SocketAddr::new(IpAddr::V6(Ipv6Addr::LOCALHOST), 4435);

    assert!(admit_handshake(&shared, 0, prefix_a));
    release_handshake(&shared);
    assert!(!admit_handshake(&shared, 0, same_prefix));
    assert!(admit_handshake(&shared, 0, other_prefix));
    release_handshake(&shared);

    let counters = shared.counters.lock().unwrap().clone();
    assert_eq!(counters.rate_limited_count, 1);
}

#[test]
fn session_slot_reservation_prevents_concurrent_overcommit() {
    let defaults = ServerSettings::for_sessions(20);
    let shared = SharedState::new(ServerSettings {
        limits: LimitSettings {
            max_sessions: 1,
            ..defaults.limits
        },
        rate_limits: defaults.rate_limits,
    });

    assert!(admit_session_slot(&shared));
    assert!(!admit_session_slot(&shared));
    release_session_slot(&shared);
    assert!(admit_session_slot(&shared));
    release_session_slot(&shared);

    let counters = shared.counters.lock().unwrap().clone();
    assert_eq!(counters.limit_exceeded_count, 1);
}

#[test]
fn stream_limit_checks_increment_refusal_counters() {
    let defaults = ServerSettings::for_sessions(20);
    let shared = SharedState::new(ServerSettings {
        limits: LimitSettings {
            max_streams_global: 1,
            ..defaults.limits
        },
        rate_limits: RateLimitSettings {
            streams_per_sec: 1,
            streams_burst: 1,
            ..defaults.rate_limits
        },
    });

    assert!(admit_stream(&shared, 0));
    assert!(!admit_stream(&shared, 0));
    release_stream(&shared);
    assert!(!admit_stream(&shared, 0));
    assert!(admit_stream(&shared, 1000));
    release_stream(&shared);

    let counters = shared.counters.lock().unwrap().clone();
    assert_eq!(counters.limit_exceeded_count, 1);
    assert_eq!(counters.rate_limited_count, 1);
}
