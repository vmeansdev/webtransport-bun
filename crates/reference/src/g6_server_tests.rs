use super::*;
use crate::g6_protocol::{
    CLASS_ACTION, CLASS_MOVE, CLASS_RAID, CLASS_RAID_JOIN, CLASS_SNAPSHOT, G6ServerCorePlan,
    observe_tick,
};
use crate::g6_protocol::{
    SNAPSHOT_DATAGRAMS, SNAPSHOT_PAYLOAD_BYTES, TickObservation, action_every_nth_tick,
    class_for_tick, ticks_due_after,
};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::path::PathBuf;
use std::sync::Arc;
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
    assert_eq!(
        counters.emitter.ack_issued, 1,
        "success must credit an issued ACK"
    );
    assert_eq!(counters.emitter.send_errors, 0);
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
    let before_unknown = counters.clone();
    assert!(!note_class(&mut counters, 99));
    assert_eq!(counters, before_unknown);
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

/// A misspelt limit must not run the server on its default while the
/// operator believes the flag took effect.
#[test]
fn an_unknown_flag_is_refused_instead_of_running_on_defaults() {
    let err = Options::parse_from(
        [
            "--sessions",
            "2",
            "--cert-pem",
            "c.pem",
            "--key-pem",
            "k.pem",
            "--max-session",
            "5",
        ]
        .map(String::from),
    )
    .expect_err("an unknown flag must be refused");
    assert_eq!(err, "g6-server: unknown flag --max-session");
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
    assert_refusals(&shared, 1, 0);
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
    assert!(
        datagram_allowed(&shared, settings.limits.max_datagram_size, 0),
        "exact datagram size must be admitted"
    );
    assert!(datagram_allowed(&shared, 64, 0));
    let counters = shared.counters.lock().unwrap().clone();
    assert_eq!(counters.limit_exceeded_count, 1);
}

/// Unvalidated source addresses cannot grow the prefix map without bound: a
/// bucket refilled to its burst is dropped, and one still short of it (a
/// refused prefix) is kept, so admission is unchanged.
#[test]
fn idle_handshake_prefix_buckets_are_swept_without_changing_admission() {
    let mut buckets = admission::PrefixBuckets::new();
    let (rate, burst) = (10, 2);
    let spoofed = 10 * admission::PrefixBuckets::MIN_SWEEP_AT as u32;
    // One new prefix per millisecond: each refills 100 ms after its handshake.
    for i in 0..spoofed {
        assert!(buckets.allow_at(PrefixKey::V4(i), u64::from(i), rate, burst));
    }
    assert!(
        buckets.len() <= 2 * admission::PrefixBuckets::MIN_SWEEP_AT,
        "the prefix map kept {} buckets",
        buckets.len()
    );
    let now = u64::from(spoofed);
    let hot = PrefixKey::V4(u32::MAX);
    assert!(buckets.allow_at(hot, now, rate, burst));
    assert!(buckets.allow_at(hot, now, rate, burst));
    // Enough new prefixes at the same instant to force another sweep.
    for i in 0..2 * admission::PrefixBuckets::MIN_SWEEP_AT as u32 {
        buckets.allow_at(PrefixKey::V6(u64::from(i)), now, rate, burst);
    }
    assert!(
        !buckets.allow_at(hot, now, rate, burst),
        "a sweep forgot an exhausted prefix"
    );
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
    let next_v4 = SocketAddr::new(IpAddr::V4(Ipv4Addr::new(10, 0, 1, 1)), 4433);
    assert!(
        admit_handshake(&shared, 0, next_v4),
        "adjacent IPv4 prefix has its own credit"
    );
    release_handshake(&shared);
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
    assert_refusals(&shared, 0, 1);
    release_stream(&shared);
    assert!(!admit_stream(&shared, 0));
    assert!(admit_stream(&shared, 1000));
    release_stream(&shared);

    let counters = shared.counters.lock().unwrap().clone();
    assert_eq!(counters.limit_exceeded_count, 1);
    assert_eq!(counters.rate_limited_count, 1);
}

#[test]
fn action_dwell_uses_only_server_instants() {
    // Archived G6 registration §6.3. A client clock on either side of
    // the server epoch must change only the echoed instant.
    for client_ns in [7, 9_000_000_000] {
        let stamp = latency_probe::Stamp {
            intended_ns: 1,
            actual_ns: client_ns,
            sequence: 42,
            echo_actual_ns: 0,
            hold_ns: 0,
            class: CLASS_ACTION,
            version: 3,
        };
        for (receive, send, dwell) in [(100, 137, 37), (105, 137, 32), (100, 100, 0)] {
            let ack = action_ack(&stamp, receive, send);
            let field = |i| u64::from_le_bytes(ack[i..i + 8].try_into().unwrap());
            assert_eq!(
                field(36),
                dwell,
                "server dwell must exclude the client clock"
            );
            assert_eq!(field(28), client_ns, "echo must preserve the client clock");
            assert_eq!(
                field(12),
                send,
                "ACK actual must identify server submission"
            );
            assert_eq!(field(20), 42);
            assert_eq!(ack[44], 2);
        }
    }
}

#[test]
fn each_wire_class_updates_only_its_own_counter() {
    for (class, expected) in [
        (0, [1, 0, 0, 0, 0]),
        (1, [0, 1, 0, 0, 0]),
        (3, [0, 0, 1, 0, 0]),
        (4, [0, 0, 0, 1, 0]),
        (5, [0, 0, 0, 0, 1]),
    ] {
        let mut counters = ServerCounters::default();
        assert!(note_class(&mut counters, class));
        assert_eq!(
            [
                counters.rx_move,
                counters.rx_action,
                counters.rx_snapshot,
                counters.rx_raid,
                counters.rx_raid_join
            ],
            expected,
            "wrong counter for wire class {class}"
        );
    }
}

fn assert_refusals(shared: &SharedState, rate: u64, capacity: u64) {
    let counters = shared.counters.lock().unwrap();
    assert_eq!(counters.rate_limited_count, rate, "rate refusal delta");
    assert_eq!(
        counters.limit_exceeded_count, capacity,
        "capacity refusal delta"
    );
}

#[test]
fn handshake_and_stream_capacity_are_independent_of_rate() {
    let peer = SocketAddr::from(([127, 0, 0, 1], 4433));
    for (cap, burst, expected_rate, expected_capacity) in [(1, 3, 0, 1), (3, 1, 1, 0)] {
        let mut settings = ServerSettings::for_sessions(20);
        settings.limits.max_handshakes_in_flight = cap;
        settings.limits.max_streams_global = cap as u64;
        settings.rate_limits.handshakes_burst = burst;
        settings.rate_limits.handshakes_burst_per_prefix = 10;
        settings.rate_limits.streams_burst = burst;
        let handshakes = SharedState::new(settings);
        assert!(admit_handshake(&handshakes, 0, peer));
        assert!(
            !admit_handshake(&handshakes, 0, peer),
            "second handshake must hit isolated constraint"
        );
        assert_refusals(&handshakes, expected_rate, expected_capacity);
        release_handshake(&handshakes);
        assert_eq!(*handshakes.handshakes_in_flight.lock().unwrap(), 0);

        let streams = SharedState::new(settings);
        assert!(admit_stream(&streams, 0));
        assert!(
            !admit_stream(&streams, 0),
            "second stream must hit isolated constraint"
        );
        assert_refusals(&streams, expected_rate, expected_capacity);
        release_stream(&streams);
        assert_eq!(*streams.streams_in_use.lock().unwrap(), 0);
    }
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn the_emitter_stops_on_the_flag_when_there_is_no_phase_file() {
    let options = Options::parse_from(
        [
            "--sessions",
            "2",
            "--cert-pem",
            "c.pem",
            "--key-pem",
            "k.pem",
        ]
        .map(String::from),
    )
    .unwrap();
    assert!(options.phase_path.is_none());
    let shared = Arc::new(SharedState::new(options.server_settings));
    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let emitter = tokio::spawn(emitter_loop(
        Arc::clone(&shared),
        None,
        options,
        Arc::clone(&stop),
    ));
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert!(!emitter.is_finished(), "runs until told to stop");
    stop.store(true, std::sync::atomic::Ordering::Relaxed);
    tokio::time::timeout(Duration::from_secs(1), emitter)
        .await
        .expect("the emitter stops within a tick of the flag")
        .expect("the emitter does not panic");
    let measurements = shared.measurements.lock().unwrap();
    assert!(measurements.steady_start.is_some(), "the steady phase ran");
}

fn report(joined: u64, panicked: u64, aborted: u64) -> SessionTaskReport {
    SessionTaskReport {
        joined,
        panicked,
        aborted,
    }
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn finished_session_tasks_are_joined_before_the_deadline() {
    let mut sessions = SessionTasks::new();
    for delay_ms in [0, 10, 50] {
        sessions.spawn(tokio::time::sleep(Duration::from_millis(delay_ms)));
    }
    let start = tokio::time::Instant::now();
    let deadline = start + Duration::from_millis(100);
    assert_eq!(
        sessions.join_until(deadline).await,
        report(3, 0, 0),
        "every session that ended was joined"
    );
    assert_eq!(
        start.elapsed(),
        Duration::from_millis(50),
        "the join returns when the last session ends, not at the deadline"
    );
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn a_panicked_session_task_is_reported_in_the_summary() {
    let mut sessions = SessionTasks::new();
    sessions.spawn(async {});
    sessions.spawn(async { panic!("session task panic under test") });
    let tasks = sessions
        .join_until(tokio::time::Instant::now() + Duration::from_millis(100))
        .await;
    assert_eq!(tasks, report(1, 1, 0), "the panicked session is counted");

    let options = Options::parse_from(
        [
            "--sessions",
            "2",
            "--cert-pem",
            "c.pem",
            "--key-pem",
            "k.pem",
        ]
        .map(String::from),
    )
    .unwrap();
    let summary = build_summary_json(
        &options,
        &G6ServerCorePlan::registered(),
        &ServerCounters::default(),
        RawConnectionStats::default(),
        &MeasurementState::default(),
        "stop",
        tasks,
    );
    assert!(
        summary.ends_with("\"sessionTasks\":{\"joined\":1,\"panicked\":1,\"aborted\":0}}}"),
        "summary reports session tasks: {summary}"
    );
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn a_helper_panic_marks_its_session_panicked() {
    let mut sessions = SessionTasks::new();
    sessions.spawn(async {
        let mut helpers = tokio::task::JoinSet::new();
        helpers.spawn(async {});
        helpers.spawn(async { panic!("stream rejector panic under test") });
        join_helpers(helpers).await;
    });
    sessions.spawn(async {
        let mut helpers = tokio::task::JoinSet::new();
        helpers.spawn(async {});
        join_helpers(helpers).await;
    });
    assert_eq!(
        sessions
            .join_until(tokio::time::Instant::now() + Duration::from_millis(100))
            .await,
        report(1, 1, 0),
        "a helper panic is re-raised by its session and only that one"
    );
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn a_session_still_running_at_the_deadline_is_aborted() {
    let mut sessions = SessionTasks::new();
    sessions.spawn(std::future::pending());
    sessions.spawn(tokio::time::sleep(Duration::from_millis(20)));
    let start = tokio::time::Instant::now();
    let tasks = sessions
        .join_until(start + Duration::from_millis(100))
        .await;
    assert_eq!(
        start.elapsed(),
        Duration::from_millis(100),
        "shutdown waits for a stuck session only until the deadline"
    );
    assert_eq!(tasks, report(1, 0, 1), "the stuck session is aborted");
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn finished_session_tasks_are_reaped_on_each_spawn() {
    let mut sessions = SessionTasks::new();
    sessions.spawn(async {});
    sessions.spawn(async {});
    tokio::task::yield_now().await;
    sessions.spawn(std::future::pending());
    assert_eq!(sessions.len(), 1, "finished sessions leave the set");
    assert_eq!(
        sessions.join_until(tokio::time::Instant::now()).await,
        report(2, 0, 1),
        "reaped sessions still count as joined"
    );
}

/// A connection the acceptor let in just before it stopped: registered for
/// the close, and ending only once closed.
fn late_session(
    registry: &std::sync::Arc<std::sync::Mutex<Vec<tokio::sync::oneshot::Sender<()>>>>,
) -> impl std::future::Future<Output = ()> + Send + 'static {
    let (closed_tx, closed_rx) = tokio::sync::oneshot::channel();
    registry.lock().unwrap().push(closed_tx);
    async move {
        let _ = closed_rx.await;
    }
}

#[tokio::test]
async fn a_connection_accepted_as_the_acceptor_stops_is_closed_and_joined() {
    let registry = std::sync::Arc::default();
    let acceptor = tokio::spawn({
        let registry = std::sync::Arc::clone(&registry);
        async move {
            // As long as the acceptor's last 250 ms accept timeout.
            tokio::time::sleep(Duration::from_millis(150)).await;
            let mut sessions = SessionTasks::new();
            sessions.spawn(late_session(&registry));
            sessions
        }
    });
    let ended = close_and_join(
        acceptor,
        || {
            for closed in registry.lock().unwrap().drain(..) {
                let _ = closed.send(());
            }
        },
        Duration::from_millis(100),
    )
    .await
    .expect("acceptor joined");
    assert_eq!(
        ended,
        report(1, 0, 0),
        "the late connection was closed and its task joined, not aborted"
    );
}

#[tokio::test]
async fn the_close_grace_starts_at_the_close() {
    let (closed_tx, closed_rx) = tokio::sync::oneshot::channel::<()>();
    let mut sessions = SessionTasks::new();
    // Ends 50 ms after its connection is closed, well within the grace.
    sessions.spawn(async move {
        let _ = closed_rx.await;
        tokio::time::sleep(Duration::from_millis(50)).await;
    });
    let acceptor = tokio::spawn(async move { sessions });
    let ended = close_and_join(
        acceptor,
        || {
            // A close that takes longer than the grace itself.
            std::thread::sleep(std::time::Duration::from_millis(150));
            let _ = closed_tx.send(());
        },
        Duration::from_millis(100),
    )
    .await
    .expect("acceptor joined");
    assert_eq!(
        ended,
        report(1, 0, 0),
        "a session that ends within the grace after the close is joined"
    );
}
