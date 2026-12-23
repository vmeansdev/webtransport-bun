use super::*;
use std::time::{SystemTime, UNIX_EPOCH};

fn grid(anchor: Instant) -> DatagramSchedule {
    DatagramSchedule {
        anchor,
        anchor_ns: 0,
        period_ns: 10_000_000,
        burst: 1,
        index: 1,
    }
}
fn store(path: PathBuf) -> Diagnostics {
    Diagnostics {
        path,
        reports: Mutex::new(Vec::new()),
    }
}
fn path(label: &str) -> PathBuf {
    std::env::temp_dir().join(format!(
        "wt-schedule-{label}-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ))
}
#[test]
fn disabled_and_unsupported_shapes() {
    let now = Instant::now();
    let mut disabled = SessionDiagnostic::new(
        None,
        0,
        grid(now),
        now,
        Duration::from_secs(1),
        100,
        8,
        Duration::ZERO,
        0,
    );
    disabled.datagram_tick(grid(now), now + Duration::from_secs(1), now);
    disabled.datagram_result(true);
    disabled.stream_begin(now, now, Duration::from_millis(125), now, true);
    disabled.stream_opened();
    disabled.stream_written();
    disabled.stream_result(true);
    disabled.finish(EndReason::WindowElapsed, grid(now), Duration::from_secs(1));
    disabled.cleanup_complete();
    assert!(disabled.report.is_none());
    let check = |mode, arrival, dg, st, stamp, ramp, reader| {
        let options = super::super::RunOptions {
            mode,
            url: "https://127.0.0.1:4433/",
            num_sessions: 1,
            ramp,
            duration: Duration::from_secs(1),
            datagrams_per_sec: dg,
            streams_per_sec: st,
            reconnect_hold: Duration::ZERO,
            skip_probes: true,
            payload_bytes: 0,
            arrival,
            tick_hz: 0,
            latency_stamp: stamp,
            datagram_group: 1,
            budgets: super::super::ErrorBudgets {
                max_session_errors: 0,
                max_datagram_errors: 0,
                max_stream_errors: 0,
            },
        };
        validate(&options, reader)
    };
    assert!(
        check(
            ClientMode::Load,
            ArrivalProfile::Uniform,
            80,
            8,
            false,
            Duration::ZERO,
            false
        )
        .is_ok()
    );
    for (mode, arrival, dg, st, stamp, ramp, reader) in [
        (
            ClientMode::Reconnect,
            ArrivalProfile::Uniform,
            80,
            8,
            false,
            Duration::ZERO,
            false,
        ),
        (
            ClientMode::Load,
            ArrivalProfile::Tick,
            80,
            8,
            false,
            Duration::ZERO,
            false,
        ),
        (
            ClientMode::Load,
            ArrivalProfile::Uniform,
            200,
            8,
            false,
            Duration::ZERO,
            false,
        ),
        (
            ClientMode::Load,
            ArrivalProfile::Uniform,
            81,
            8,
            false,
            Duration::ZERO,
            false,
        ),
        (
            ClientMode::Load,
            ArrivalProfile::Uniform,
            80,
            0,
            false,
            Duration::ZERO,
            false,
        ),
        (
            ClientMode::Load,
            ArrivalProfile::Uniform,
            80,
            8,
            true,
            Duration::ZERO,
            false,
        ),
        (
            ClientMode::Load,
            ArrivalProfile::Uniform,
            80,
            8,
            false,
            Duration::from_secs(1),
            false,
        ),
        (
            ClientMode::Load,
            ArrivalProfile::Uniform,
            80,
            8,
            false,
            Duration::ZERO,
            true,
        ),
    ] {
        assert!(check(mode, arrival, dg, st, stamp, ramp, reader).is_err());
    }
}
#[test]
fn readiness_backlog_deadline_and_hook_omissions() {
    let anchor = Instant::now();
    let mut schedule = grid(anchor);
    let start = schedule.window_start(anchor + Duration::from_millis(25), false);
    assert_eq!(
        schedule.index, 3,
        "readiness skips indices before the window"
    );
    let store = store(path("unused"));
    {
        let mut d = SessionDiagnostic::new(
            Some(&store),
            0,
            schedule,
            start,
            Duration::from_secs(1),
            100,
            8,
            Duration::ZERO,
            2,
        );
        d.datagram_tick(
            schedule,
            start + Duration::from_secs(1),
            anchor + Duration::from_millis(55),
        );
        d.datagram_result(true);
        schedule.index += 1;
        let previous = schedule.index;
        assert_eq!(schedule.catch_up(anchor + Duration::from_millis(55)), 2);
        d.datagram_cursor(schedule, previous);
        d.finish(EndReason::WindowElapsed, schedule, Duration::from_secs(1));
        d.cleanup_complete();
    }
    let mut reports = store.reports.lock().unwrap();
    let r = &mut reports[0];
    assert!(r.consistent());
    assert_eq!(r.initial_skipped_before_window, 2);
    assert_eq!(
        r.dg_end_index - r.dg_first_index,
        100,
        "pre-window skips are outside the denominator"
    );
    assert_eq!((r.dg_ticks, r.dg_late, r.dg_skipped), (1, 1, 2));
    assert_eq!(r.dg_end_index - r.dg_terminal_index, 97);
    // Causal omission and duplicate controls use the recorded scheduler cursor.
    r.dg_skipped -= 1;
    assert!(!r.consistent(), "omitting a skip must not become a cutoff");
    r.dg_skipped += 2;
    assert!(!r.consistent(), "duplicating a skip must not pass");
    r.dg_skipped -= 1;
    r.dg_accepted += 1;
    assert!(
        !r.consistent(),
        "duplicating an accepted result must not pass"
    );
    r.dg_accepted -= 1;
    assert!(r.consistent());
    let c = Counters::default();
    assert!(
        !Diagnostics::matches_counters(&reports, &c),
        "independent send counter detects a missing event"
    );
    c.datagrams_sent.store(1, Ordering::Release);
    assert!(Diagnostics::matches_counters(&reports, &c));
}
#[test]
fn late_stream_fin_failure_and_cancel_are_distinct() {
    let now = Instant::now();
    let schedule = grid(now);
    let store = store(path("unused"));
    {
        let mut d = SessionDiagnostic::new(
            Some(&store),
            0,
            schedule,
            now,
            Duration::from_secs(1),
            100,
            8,
            Duration::ZERO,
            0,
        );
        let period = Duration::from_millis(125);
        d.stream_begin(now + period * 2, now, period, now + period * 3, false);
        d.stream_opened();
        d.stream_written();
        d.stream_result(false);
        d.stream_begin(now + period * 3, now, period, now + period * 3, true);
        d.stream_opened(); // Future dropped while writing.
    }
    let reports = store.reports.lock().unwrap();
    let r = &reports[0];
    assert_eq!(r.reason, EndReason::Cancelled);
    assert!(!r.finished);
    assert_eq!(
        (r.stream_consumed, r.stream_skipped, r.stream_late),
        (2, 2, 1)
    );
    assert_eq!(
        (r.intended_uni, r.intended_bidi, r.actual_uni, r.actual_bidi),
        (1, 1, 1, 1)
    );
    assert_eq!(
        (
            r.stream_opened,
            r.stream_written,
            r.stream_failed_fin,
            r.stream_cancelled
        ),
        (2, 1, 1, 1)
    );
    assert!(!r.consistent(), "cancelled sessions cannot qualify");
}
#[test]
fn records_and_writer_fail_closed() {
    let dir = path("writer");
    std::fs::create_dir(&dir).unwrap();
    let store = store(dir.join("report.jsonl"));
    let c = Counters::default();
    assert!(store.write(1, &c).is_err(), "missing record");
    let now = Instant::now();
    let mut schedule = grid(now);
    schedule.index = 0;
    for _ in 0..2 {
        let mut d = SessionDiagnostic::new(
            Some(&store),
            0,
            schedule,
            now,
            Duration::ZERO,
            100,
            8,
            Duration::ZERO,
            0,
        );
        d.finish(EndReason::WindowElapsed, schedule, Duration::from_secs(1));
        d.cleanup_complete();
    }
    assert!(store.write(2, &c).is_err(), "duplicate index");
    store.reports.lock().unwrap().pop();
    assert!(store.write(1, &c).is_ok());
    assert!(store.write(1, &c).is_err(), "existing destination");
    let json: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(dir.join("report.jsonl")).unwrap()).unwrap();
    assert_eq!(json["scheduler"], "uniform-timer");
    assert_eq!(json["reason"], "window-elapsed");
    std::fs::remove_dir_all(dir).unwrap();
    let bad = store_for_missing_parent();
    assert!(bad.write(0, &c).is_err(), "writer failure");
}
fn store_for_missing_parent() -> Diagnostics {
    store(path("absent").join("report.jsonl"))
}

#[tokio::test]
async fn actual_session_hooks_reconcile_and_report_window_end() {
    use wtransport::{Endpoint, Identity, ServerConfig};
    tokio::time::timeout(Duration::from_secs(8), async {
        let server = Endpoint::server(
            ServerConfig::builder()
                .with_bind_default(0)
                .with_identity(Identity::self_signed(["localhost"]).unwrap())
                .build(),
        )
        .unwrap();
        let client = Endpoint::client(super::super::socket::client_config()).unwrap();
        let url = format!("https://127.0.0.1:{}", server.local_addr().unwrap().port());
        let (conn, peer) = tokio::join!(client.connect(&url), async {
            server.accept().await.await.unwrap().accept().await.unwrap()
        });
        let counters = Counters {
            diagnostics: Some(store(path("unused"))),
            ..Default::default()
        };
        let schedule = grid(Instant::now());
        super::super::run_session(
            conn.unwrap(),
            Duration::from_secs(1),
            super::super::SessionLoad {
                stream_deadline: std::time::Instant::now() + std::time::Duration::from_secs(8),
                diagnostic_index: 0,
                stream_phase: Duration::ZERO,
                clock: None,
                reader: None,
                schedule,
                datagrams_per_sec: 100,
                streams_per_sec: 2,
                payload_bytes: 0,
                latency: None,
                join: None,
            },
            &counters,
        )
        .await;
        let reports = counters
            .diagnostics
            .as_ref()
            .unwrap()
            .reports
            .lock()
            .unwrap();
        assert_eq!(reports.len(), 1);
        let r = &reports[0];
        assert_eq!(r.reason, EndReason::WindowElapsed);
        assert!(r.consistent(), "timer report must reconcile: {}", r.json());
        assert!(r.dg_accepted > 0 && r.stream_completed > 0);
        assert!(Diagnostics::matches_counters(&reports, &counters));
        assert_ne!(
            counters.closes.json(),
            crate::close_outcome::CloseOutcomes::default().json(),
            "a finished session records how its close ended"
        );
        drop(peer);
    })
    .await
    .expect("session diagnostic watchdog");
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum GatePoint {
    AfterOpen,
    AfterWrite,
}
pub(crate) struct TestStreamGate {
    point: GatePoint,
    reached: tokio::sync::Notify,
    release: tokio::sync::Notify,
}
pub(crate) async fn test_gate(counters: &Counters, point: GatePoint) {
    if let Some(gate) = &counters.test_stream_gate
        && gate.point == point
    {
        gate.reached.notify_one();
        gate.release.notified().await;
    }
}
async fn connected() -> (wtransport::Connection, wtransport::Connection) {
    use wtransport::{Endpoint, Identity, ServerConfig};
    let server = Endpoint::server(
        ServerConfig::builder()
            .with_bind_default(0)
            .with_identity(Identity::self_signed(["localhost"]).unwrap())
            .build(),
    )
    .unwrap();
    let client = Endpoint::client(super::super::socket::client_config()).unwrap();
    let url = format!("https://127.0.0.1:{}", server.local_addr().unwrap().port());
    let (conn, peer) = tokio::join!(client.connect(&url), async {
        server.accept().await.await.unwrap().accept().await.unwrap()
    });
    (conn.unwrap(), peer)
}
fn load(schedule: DatagramSchedule) -> super::super::SessionLoad {
    super::super::SessionLoad {
        stream_deadline: std::time::Instant::now() + std::time::Duration::from_secs(8),
        diagnostic_index: 0,
        stream_phase: Duration::ZERO,
        clock: None,
        reader: None,
        schedule,
        datagrams_per_sec: 100,
        streams_per_sec: 2,
        payload_bytes: 0,
        latency: None,
        join: None,
    }
}
#[test]
fn deadlines_preserve_consumed_and_unconsumed_slots() {
    let now = Instant::now();
    let schedule = grid(now);
    let store = store(path("unused"));
    {
        let mut d = SessionDiagnostic::new(
            Some(&store),
            0,
            schedule,
            now,
            Duration::from_secs(1),
            100,
            8,
            Duration::ZERO,
            0,
        );
        let period = Duration::from_millis(125);
        let end = now + Duration::from_secs(1);
        d.stream_deadline(now + period * 6, now, period, end, end);
        d.stream_deadline(end, now, period, end, end);
        d.finish(EndReason::WindowElapsed, schedule, Duration::from_secs(1));
        d.cleanup_complete();
    }
    let reports = store.reports.lock().unwrap();
    let r = &reports[0];
    assert_eq!(
        (
            r.stream_consumed,
            r.stream_discarded_at_deadline,
            r.stream_outside_window
        ),
        (1, 1, 1)
    );
    assert_eq!(
        (r.stream_skipped, r.stream_next_index, r.stream_attempts),
        (6, 7, 0)
    );
    assert_eq!(r.stream_nominal - r.stream_next_index, 1);
    assert!(r.consistent());
}
#[tokio::test]
async fn real_peer_close_is_not_a_completed_window() {
    tokio::time::timeout(Duration::from_secs(8), async {
        let (conn, peer) = connected().await;
        let counters = Counters {
            diagnostics: Some(store(path("peer-close"))),
            ..Default::default()
        };
        let schedule = grid(Instant::now());
        tokio::join!(
            super::super::run_session(conn, Duration::from_secs(2), load(schedule), &counters),
            async {
                tokio::time::sleep(Duration::from_millis(50)).await;
                peer.close(1u32.into(), b"early close");
            }
        );
        let store = counters.diagnostics.as_ref().unwrap();
        {
            let mut reports = store.reports.lock().unwrap();
            let r = &mut reports[0];
            assert!(matches!(
                r.reason,
                EndReason::PeerClosed | EndReason::ReceiveFailed
            ));
            assert!(
                r.drive_elapsed_ns < r.duration_ns,
                "drain must not extend drive duration"
            );
            assert!(!r.consistent(), "early exit cannot qualify");
            let observed = r.reason;
            r.reason = EndReason::WindowElapsed;
            assert!(
                !r.consistent(),
                "a deadline label cannot replace elapsed drive time"
            );
            r.reason = observed;
        }
        assert!(store.write(1, &counters).is_err());
        let evidence = std::fs::read_to_string(&store.path).unwrap();
        let row: serde_json::Value = serde_json::from_str(evidence.trim()).unwrap();
        assert_ne!(row["reason"], "window-elapsed");
        std::fs::remove_file(&store.path).unwrap();
    })
    .await
    .expect("peer close watchdog");
}
async fn stream_gate_case(point: GatePoint, cancel: bool) {
    let (conn, peer) = connected().await;
    let witness = conn.clone();
    let gate = std::sync::Arc::new(TestStreamGate {
        point,
        reached: tokio::sync::Notify::new(),
        release: tokio::sync::Notify::new(),
    });
    let counters = std::sync::Arc::new(Counters {
        diagnostics: Some(store(path("stream-gate"))),
        test_stream_gate: Some(gate.clone()),
        ..Default::default()
    });
    let task_counters = counters.clone();
    let task = tokio::spawn(async move {
        let schedule = grid(Instant::now());
        super::super::run_session(conn, Duration::from_secs(2), load(schedule), &task_counters)
            .await;
    });
    gate.reached.notified().await;
    if cancel {
        task.abort();
        assert!(task.await.unwrap_err().is_cancelled());
        drop(peer);
    } else {
        peer.close(1u32.into(), b"fail stream after stage");
        let _ = witness.closed().await;
        gate.release.notify_one();
        task.await.unwrap();
    }
    let store = counters.diagnostics.as_ref().unwrap();
    {
        let reports = store.reports.lock().unwrap();
        assert_eq!(reports.len(), 1);
        let r = &reports[0];
        assert_eq!(r.stream_opened, 1);
        if point == GatePoint::AfterWrite {
            assert_eq!(r.stream_written, 1);
        }
        if cancel {
            assert_eq!(r.reason, EndReason::Cancelled);
            assert_eq!(r.stream_cancelled, 1);
        } else if point == GatePoint::AfterOpen {
            assert_eq!(r.stream_failed_write, 1);
        } else {
            assert_eq!(r.stream_failed_fin, 1);
        }
        assert_ne!(r.reason, EndReason::WindowElapsed);
    }
    assert!(store.write(1, &counters).is_err());
    let raw = std::fs::read_to_string(&store.path).unwrap();
    let row: serde_json::Value = serde_json::from_str(raw.trim()).unwrap();
    assert_eq!(row["streams"]["opened"], 1);
    assert_eq!(
        row["streams"][if cancel {
            "cancelled"
        } else if point == GatePoint::AfterOpen {
            "failedWrite"
        } else {
            "failedFin"
        }],
        1
    );
    std::fs::remove_file(&store.path).unwrap();
}
#[tokio::test]
async fn real_stream_failure_and_cancellation_reject_incomplete() {
    tokio::time::timeout(Duration::from_secs(12), async {
        stream_gate_case(GatePoint::AfterOpen, false).await;
        stream_gate_case(GatePoint::AfterWrite, false).await;
        stream_gate_case(GatePoint::AfterOpen, true).await;
        stream_gate_case(GatePoint::AfterWrite, true).await;
    })
    .await
    .expect("stream stage watchdog");
}
#[tokio::test]
async fn real_disabled_normal_path_completes() {
    tokio::time::timeout(Duration::from_secs(8), async {
        let (conn, peer) = connected().await;
        let counters = Counters::default();
        super::super::run_session(
            conn,
            Duration::from_secs(1),
            load(grid(Instant::now())),
            &counters,
        )
        .await;
        assert!(counters.diagnostics.is_none());
        assert!(counters.datagrams_sent.load(Ordering::Acquire) > 0);
        assert!(counters.load_streams_opened.load(Ordering::Acquire) > 0);
        assert_eq!(counters.datagrams_err.load(Ordering::Acquire), 0);
        assert_eq!(counters.streams_err.load(Ordering::Acquire), 0);
        drop(peer);
    })
    .await
    .expect("disabled diagnostic watchdog");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn join_wiring_suffixes_blocked_write_phase_across_reap() {
    let (conn, peer) = connected().await;
    let gate = std::sync::Arc::new(TestStreamGate {
        point: GatePoint::AfterWrite,
        reached: tokio::sync::Notify::new(),
        release: tokio::sync::Notify::new(),
    });
    let counters = std::sync::Arc::new(Counters {
        diagnostics: Some(store(path("join-write-wiring"))),
        test_stream_gate: Some(gate.clone()),
        ..Default::default()
    });
    let tasks = crate::join_diagnostics::JoinTasks::for_test(2);
    let task_counters = counters.clone();
    let task_tasks = tasks.clone();
    let session = tokio::spawn(async move {
        let mut session_load = load(grid(Instant::now()));
        session_load.join = Some(task_tasks.get(0).expect("wired join record"));
        super::super::run_session(conn, Duration::from_secs(2), session_load, &task_counters).await;
    });
    tokio::time::timeout(Duration::from_secs(5), gate.reached.notified())
        .await
        .expect("blocked write await reached the gate");
    let filler = tokio::spawn(async {
        std::future::pending::<()>().await;
    });
    let error = tokio::time::timeout(
        Duration::from_secs(20),
        crate::reap::reap(
            vec![session, filler],
            Duration::ZERO,
            Duration::from_secs(1),
            Some(&tasks),
        ),
    )
    .await
    .expect("bounded reap window")
    .expect_err("unfinished session task must fail the join");
    assert_eq!(
        error.split(" | ").next().expect("primary error"),
        "load-client: incomplete tasks: overdue=2 panicked=0 cancelled=2 pending=0",
        "primary counts must stay verbatim under wired diagnostics: {error}"
    );
    assert!(
        error.contains(" | joinDiag cutoffNs="),
        "join wiring must append the diagnostic suffix: {error}"
    );
    assert!(
        error.contains("overdue=2 unknown=1 noRecord=0"),
        "wired capture must count the tracked unmarked handle as unknown: {error}"
    );
    assert!(
        error.contains(" wait write=1"),
        "the write phase mark must be observed across the real blocked write await: {error}"
    );
    assert!(
        error.contains("t0 write waitedNs=") && !error.contains("t0 write waitedNs=unknown"),
        "the cutoff sampled across the real wait must yield a numeric waitedNs: {error}"
    );
    assert!(
        error.contains("outcome=cancelled"),
        "the aborted session task must report its outcome: {error}"
    );
    gate.release.notify_one();
    drop(peer);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn join_wiring_grace_path_captures_phase_before_abort() {
    let (conn, peer) = connected().await;
    let gate = std::sync::Arc::new(TestStreamGate {
        point: GatePoint::AfterWrite,
        reached: tokio::sync::Notify::new(),
        release: tokio::sync::Notify::new(),
    });
    let counters = std::sync::Arc::new(Counters {
        diagnostics: Some(store(path("join-grace-wiring"))),
        test_stream_gate: Some(gate.clone()),
        ..Default::default()
    });
    let tasks = crate::join_diagnostics::JoinTasks::for_test(1);
    let task_counters = counters.clone();
    let task_tasks = tasks.clone();
    let session = tokio::spawn(async move {
        let mut session_load = load(grid(Instant::now()));
        session_load.join = Some(task_tasks.get(0).expect("wired join record"));
        super::super::run_session(conn, Duration::from_secs(2), session_load, &task_counters).await;
    });
    tokio::time::timeout(Duration::from_secs(5), gate.reached.notified())
        .await
        .expect("blocked write await reached the gate");
    let error = tokio::time::timeout(
        Duration::from_secs(20),
        crate::reap::reap(
            vec![session],
            Duration::from_millis(250),
            Duration::from_secs(1),
            Some(&tasks),
        ),
    )
    .await
    .expect("bounded reap window")
    .expect_err("a session task parked at the gate must survive the grace and abort");
    assert_eq!(
        error.split(" | ").next().expect("primary error"),
        "load-client: incomplete tasks: overdue=1 panicked=0 cancelled=1 pending=0",
        "grace expiry must keep the primary error verbatim: {error}"
    );
    assert!(
        error.contains("overdue=1 unknown=0 noRecord=0"),
        "the grace path must capture the wired record: {error}"
    );
    assert!(
        error.contains("t0 write waitedNs=") && !error.contains("t0 write waitedNs=unknown"),
        "the phase entered before the grace cutoff must stay numeric: {error}"
    );
    gate.release.notify_one();
    drop(peer);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn disabled_join_wiring_leaves_primary_error_verbatim() {
    let (conn, peer) = connected().await;
    let gate = std::sync::Arc::new(TestStreamGate {
        point: GatePoint::AfterWrite,
        reached: tokio::sync::Notify::new(),
        release: tokio::sync::Notify::new(),
    });
    let counters = std::sync::Arc::new(Counters {
        diagnostics: Some(store(path("join-disabled-wiring"))),
        test_stream_gate: Some(gate.clone()),
        ..Default::default()
    });
    let task_counters = counters.clone();
    let session = tokio::spawn(async move {
        super::super::run_session(
            conn,
            Duration::from_secs(2),
            load(grid(Instant::now())),
            &task_counters,
        )
        .await;
    });
    tokio::time::timeout(Duration::from_secs(5), gate.reached.notified())
        .await
        .expect("blocked write await reached the gate");
    let filler = tokio::spawn(async {
        std::future::pending::<()>().await;
    });
    let error = tokio::time::timeout(
        Duration::from_secs(20),
        crate::reap::reap(
            vec![session, filler],
            Duration::ZERO,
            Duration::from_secs(1),
            None,
        ),
    )
    .await
    .expect("bounded reap window")
    .expect_err("unfinished tasks must fail the join");
    assert_eq!(
        error, "load-client: incomplete tasks: overdue=2 panicked=0 cancelled=2 pending=0",
        "unwired joins must keep the primary error byte-identical"
    );
    assert!(
        !error.contains("joinDiag"),
        "unwired joins must print no diagnostic suffix: {error}"
    );
    gate.release.notify_one();
    drop(peer);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mixed_datagrams_progress_while_stream_finish_is_blocked() {
    use std::sync::Arc;
    tokio::time::timeout(Duration::from_secs(14), async {
        let mut stalled = Vec::new();
        for rate in [1, 5, 10, 15] {
            let (conn, peer) = connected().await;
            let gate = Arc::new(TestStreamGate {
                point: GatePoint::AfterWrite,
                reached: tokio::sync::Notify::new(),
                release: tokio::sync::Notify::new(),
            });
            let counters = Arc::new(Counters {
                test_stream_gate: Some(gate.clone()),
                ..Default::default()
            });
            let options = super::super::RunOptions {
                num_sessions: 1,
                datagrams_per_sec: rate,
                streams_per_sec: 2,
                ..crate::tests::run_options()
            };
            let driver = super::super::session_load::start_driver(&counters, &options).unwrap();
            let mut work = load(grid(Instant::now() + Duration::from_millis(100)));
            work.schedule.period_ns = 1_000_000_000 / rate;
            work.datagrams_per_sec = rate;
            work.clock = driver.as_ref().map(|d| d.clock(0));
            let counts = counters.clone();
            let task = tokio::spawn(async move {
                super::super::run_session(conn, Duration::from_secs(3), work, &counts).await;
            });
            gate.reached.notified().await;
            let before = counters.datagrams_sent.load(Ordering::Acquire);
            let progress = tokio::time::timeout(Duration::from_millis(1500), async {
                loop {
                    let packet = peer.receive_datagram().await.unwrap();
                    assert!(packet.payload().starts_with(b"load:datagram:"));
                    if counters.datagrams_sent.load(Ordering::Acquire) > before {
                        break;
                    }
                }
            })
            .await;
            if progress.is_err() {
                stalled.push(rate);
            }
            task.abort();
            assert!(task.await.unwrap_err().is_cancelled());
            if let Some(driver) = driver {
                driver.finish().unwrap();
                assert_eq!(
                    counters.datagrams_sent.load(Ordering::Acquire)
                        + counters.skipped.load(Ordering::Acquire),
                    3 * rate
                );
            }
        }
        assert!(
            stalled.is_empty(),
            "no progress while awaiting finish at {stalled:?} Hz"
        );
    })
    .await
    .expect("held stream watchdog");
}
