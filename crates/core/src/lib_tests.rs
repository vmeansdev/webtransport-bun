//! Unit tests for crate-root runtimes, knobs, channel reporting, discard drains, and session counters.

use super::{
    CHANNEL_DELIVERY_FAILURE_COUNT, DISCARD_DRAIN_CONCURRENCY, SessionCounters,
    parse_server_udp_send_buffer_bytes, parse_stderr_warnings, report_channel_failure,
    run_bounded_discard, send_startup_result,
};
use crate::engine::for_tests;
use crate::engine::{DEFAULT_SERVER_WORKER_THREADS, parse_server_worker_threads};
use crate::server_metrics::ServerMetrics;
use crate::session_registry::StreamDiscardState;
use crate::test_support::{diagnostic_child, one_test_passed, run_exact_child};
use std::collections::HashSet;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;
use tokio::sync::Semaphore;

#[test]
fn only_the_literal_one_enables_stderr_warnings() {
    assert!(parse_stderr_warnings(Some("1")));
    assert!(parse_stderr_warnings(Some(" 1 ")));
    assert!(!parse_stderr_warnings(None));
    assert!(!parse_stderr_warnings(Some("")));
    assert!(!parse_stderr_warnings(Some("true")));
    assert!(!parse_stderr_warnings(Some("0")));
}

// The runtime is process-global. An inherited measurement override must not
// change either default-topology test or be removed from other running tests.
fn isolated_default_worker_test() -> bool {
    const KEY: &str = "WEBTRANSPORT_NATIVE_SERVER_WORKERS";
    if std::env::var_os(KEY).is_none() {
        return false;
    }
    let test = std::thread::current();
    let mut command = std::process::Command::new(std::env::current_exe().unwrap());
    command.env_remove(KEY);
    run_exact_child(command, test.name().unwrap(), Duration::from_secs(20))
        .unwrap_or_else(|reason| panic!("{reason}"));
    true
}

#[test]
fn server_runtime_has_two_workers() {
    if isolated_default_worker_test() {
        return;
    }
    assert_eq!(
        for_tests().server_runtime().metrics().num_workers(),
        2,
        "server runtime must keep two workers; at one it drops 80-95% of \
         datagrams under sustained load"
    );
}

#[test]
fn server_runtime_runs_tasks_on_two_wt_server_threads() {
    if isolated_default_worker_test() {
        return;
    }
    let mut releases = Vec::new();
    let (tx, rx) = std::sync::mpsc::channel();

    for _ in 0..2 {
        let (release, wait) = std::sync::mpsc::channel::<()>();
        releases.push(release);
        let tx = tx.clone();
        for_tests().server_runtime().spawn(async move {
            let thread = std::thread::current();
            let _ = tx.send((thread.id(), thread.name().unwrap_or_default().to_string()));
            let _ = wait.recv_timeout(Duration::from_secs(12));
        });
    }
    drop(tx);

    let mut observed = Vec::new();
    for _ in 0..2 {
        observed.push(
            rx.recv_timeout(Duration::from_secs(10))
                .expect("two worker threads must occupy the rendezvous at once"),
        );
    }

    drop(releases);
    let distinct: HashSet<_> = observed.iter().map(|(id, _)| *id).collect();
    assert_eq!(distinct.len(), 2, "expected two distinct worker threads");
    for (_, name) in &observed {
        assert!(
            name == "wt-server",
            "worker thread named {name:?} must keep the wt-server name"
        );
    }
}

#[test]
fn client_runtime_stays_single_worker() {
    assert_eq!(for_tests().client_runtime().metrics().num_workers(), 1);
}

static CHANNEL_COUNTER_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[test]
fn report_channel_failure_counts_failures() {
    let _guard = CHANNEL_COUNTER_LOCK.lock().unwrap();
    CHANNEL_DELIVERY_FAILURE_COUNT.store(0, Ordering::Relaxed);
    report_channel_failure("test");
    assert_eq!(CHANNEL_DELIVERY_FAILURE_COUNT.load(Ordering::Relaxed), 1);
}

#[test]
fn send_startup_result_handles_disconnected_receiver() {
    let _guard = CHANNEL_COUNTER_LOCK.lock().unwrap();
    CHANNEL_DELIVERY_FAILURE_COUNT.store(0, Ordering::Relaxed);
    let (tx, rx) = std::sync::mpsc::channel::<std::result::Result<u16, String>>();
    drop(rx);
    let mut opt = Some(tx);
    send_startup_result(&mut opt, Err("boom".to_string()));
    assert!(opt.is_none());
    assert_eq!(CHANNEL_DELIVERY_FAILURE_COUNT.load(Ordering::Relaxed), 1);
}

#[tokio::test(flavor = "current_thread")]
async fn bounded_discard_stall_does_not_block_other_streams() {
    let permits = Arc::new(Semaphore::new(DISCARD_DRAIN_CONCURRENCY));
    let discard = StreamDiscardState::for_test();

    let (started, polled) = tokio::sync::oneshot::channel();
    let stalled = tokio::spawn(run_bounded_discard(
        Arc::clone(&permits),
        discard.clone(),
        Duration::from_secs(60),
        async move {
            started.send(()).unwrap();
            std::future::pending().await
        },
    ));
    tokio::time::timeout(Duration::from_secs(2), polled)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(permits.available_permits(), DISCARD_DRAIN_CONCURRENCY - 1);

    for _ in 0..8 {
        run_bounded_discard(
            Arc::clone(&permits),
            discard.clone(),
            Duration::from_secs(60),
            std::future::ready(Ok(())),
        )
        .await;
    }

    assert_eq!(discard.completed(), 8);
    assert!(discard.error().is_none());
    assert!(!stalled.is_finished());
    stalled.abort();
    assert!(stalled.await.unwrap_err().is_cancelled());
    assert_eq!(permits.available_permits(), DISCARD_DRAIN_CONCURRENCY);
}

#[tokio::test(flavor = "current_thread")]
async fn bounded_discard_timeout_releases_permit_without_counting() {
    let permits = Arc::new(Semaphore::new(1));
    let discard = StreamDiscardState::for_test();

    run_bounded_discard(
        Arc::clone(&permits),
        discard.clone(),
        Duration::from_millis(50),
        std::future::pending(),
    )
    .await;

    assert_eq!(discard.completed(), 0);
    assert!(discard.error().is_none());
    assert_eq!(permits.available_permits(), 1);

    run_bounded_discard(
        permits,
        discard.clone(),
        Duration::from_millis(50),
        std::future::ready(Ok(())),
    )
    .await;
    assert_eq!(discard.completed(), 1);
}

#[tokio::test(flavor = "current_thread")]
async fn bounded_discard_records_drain_error() {
    let permits = Arc::new(Semaphore::new(DISCARD_DRAIN_CONCURRENCY));
    let discard = StreamDiscardState::for_test();
    let reset =
        crate::stream_fault::DiscardFault::Stream(crate::stream_fault::StreamFault::PeerReset(9));

    run_bounded_discard(
        permits,
        discard.clone(),
        Duration::from_secs(60),
        std::future::ready(Err(reset)),
    )
    .await;

    assert_eq!(discard.completed(), 0);
    assert_eq!(discard.error(), Some(reset));
}

#[test]
fn server_worker_threads_unset_is_the_measured_default() {
    assert_eq!(
        parse_server_worker_threads(None),
        Ok(DEFAULT_SERVER_WORKER_THREADS)
    );
    assert_eq!(DEFAULT_SERVER_WORKER_THREADS, 2);
}

#[test]
fn server_worker_threads_in_range_values_are_accepted() {
    assert_eq!(parse_server_worker_threads(Some("1")), Ok(1));
    assert_eq!(parse_server_worker_threads(Some("3")), Ok(3));
    assert_eq!(parse_server_worker_threads(Some("1024")), Ok(1024));
}

#[test]
fn server_worker_threads_out_of_range_values_are_refused() {
    assert!(parse_server_worker_threads(Some("0")).is_err());
    assert!(parse_server_worker_threads(Some("1025")).is_err());
}

#[test]
fn server_worker_threads_non_decimal_values_are_refused() {
    assert!(parse_server_worker_threads(Some("abc")).is_err());
    assert!(parse_server_worker_threads(Some("")).is_err());
    assert!(parse_server_worker_threads(Some(" 3")).is_err());
    assert!(parse_server_worker_threads(Some("+3")).is_err());
    assert!(parse_server_worker_threads(Some("3.0")).is_err());
}

#[test]
fn server_udp_send_buffer_unset_empty_and_zero_leave_socket_unchanged() {
    assert_eq!(parse_server_udp_send_buffer_bytes(None), Ok(None));
    assert_eq!(parse_server_udp_send_buffer_bytes(Some("")), Ok(None));
    assert_eq!(parse_server_udp_send_buffer_bytes(Some("0")), Ok(None));
}

#[test]
fn server_udp_send_buffer_accepts_in_range_values() {
    assert_eq!(
        parse_server_udp_send_buffer_bytes(Some("65536")),
        Ok(Some(65_536))
    );
    assert_eq!(
        parse_server_udp_send_buffer_bytes(Some("67108864")),
        Ok(Some(67_108_864))
    );
}

#[test]
fn server_udp_send_buffer_rejects_out_of_range_or_non_decimal_values() {
    for raw in [
        "1", "65535", "67108865", "abc", " 65536", "+65536", "65536.0",
    ] {
        let err = parse_server_udp_send_buffer_bytes(Some(raw))
            .expect_err("the parser must reject an invalid send-buffer knob");
        assert!(err.contains("WEBTRANSPORT_NATIVE_SERVER_UDP_SNDBUF_BYTES"));
        assert!(err.ends_with(&format!("got '{raw}'")));
    }
}

fn counters(metrics: &Arc<ServerMetrics>, id: &str) -> SessionCounters {
    metrics.sessions_active.fetch_add(1, Ordering::SeqCst);
    SessionCounters {
        engine: std::sync::Arc::clone(crate::engine::for_tests()),
        id: id.into(),
        owner_server_id: u64::MAX - 7,
        peer_ip: std::net::IpAddr::from([127, 0, 0, 1]),
        metrics: Arc::clone(metrics),
        released: false,
    }
}

#[test]
fn dropping_an_unreleased_guard_gives_the_session_slot_back() {
    let metrics = Arc::new(ServerMetrics::default());
    let other = counters(&metrics, "sess-counters-keep");
    drop(counters(&metrics, "sess-counters-drop"));
    assert_eq!(metrics.sessions_active.load(Ordering::SeqCst), 1);
    drop(other);
    assert_eq!(metrics.sessions_active.load(Ordering::SeqCst), 0);
}

#[test]
fn release_then_drop_gives_the_slot_back_once() {
    let metrics = Arc::new(ServerMetrics::default());
    let _other = counters(&metrics, "sess-counters-other");
    let mut guard = counters(&metrics, "sess-counters-release");
    guard.release();
    guard.release();
    drop(guard);
    assert_eq!(metrics.sessions_active.load(Ordering::SeqCst), 1);
}

#[test]
fn isolated_child_checks_actual_execution_and_cleanup() {
    const MODE: &str = "WT_TEST_CHILD_CONTROL";
    match std::env::var(MODE).as_deref() {
        Ok("noisy") => {
            eprint!("{}", "x".repeat(256 * 1024));
            return;
        }
        Ok("fail") => panic!("deliberate child failure"),
        Ok("stall") => {
            std::thread::sleep(Duration::from_secs(30));
            return;
        }
        _ => {}
    }
    let test = std::thread::current();
    let name = test.name().unwrap();
    let run = |filter, mode: &str, limit| {
        let mut command = std::process::Command::new(std::env::current_exe().unwrap());
        command.env(MODE, mode);
        run_exact_child(command, filter, limit)
    };
    let limit = Duration::from_secs(10);
    let missing =
        run("nonexistent_zero_test_control", "noisy", limit).expect_err("zero tests must fail");
    assert!(
        missing.contains("missing unique successful child result"),
        "{missing}"
    );
    let failed = run(name, "fail", limit).expect_err("failed child must fail");
    assert!(
        failed.contains("child failed") && failed.contains("deliberate child failure"),
        "missing failed-process evidence: {failed}"
    );
    let stalled =
        run(name, "stall", Duration::from_millis(200)).expect_err("stalled child must fail");
    assert!(
        stalled.contains("timed out") && stalled.contains("reaped"),
        "missing timeout cleanup: {stalled}"
    );
    let noisy = run(name, "noisy", limit).expect("large child output must not block exit");
    assert!(noisy.contains(&"x".repeat(256 * 1024)), "lost child stderr");
}

#[test]
fn isolated_child_requires_one_matching_libtest_result() {
    let report = "running 1 test\ntest unit ... ok\ntest result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 1 filtered out";
    assert!(one_test_passed(report, "unit"));
    assert!(
        one_test_passed(&report.replace('\n', "\r\n"), "unit"),
        "Windows line endings"
    );
    assert!(!one_test_passed(report, "other"), "wrong child identity");
    assert!(
        !one_test_passed(&report.replace("running 1 test", "running 2 tests"), "unit"),
        "multiple selected tests"
    );
    assert!(
        !one_test_passed(
            &report.replace("test unit ... ok", "test unit ... ok\ntest unit ... ok"),
            "unit"
        ),
        "duplicate child identity"
    );
    assert!(
        !one_test_passed(
            &report.replace("test unit ... ok", "test unit ... ok\ntest other ... ok"),
            "unit"
        ),
        "unrelated second test"
    );
    assert!(
        !one_test_passed(&report.replace("1 passed", "0 passed"), "unit"),
        "bad child total"
    );
    assert!(
        !one_test_passed(&format!("running 1 test\n{report}"), "unit"),
        "duplicate child selection header"
    );
    assert!(
        !one_test_passed(&format!("{report}\n{report}"), "unit"),
        "duplicate child result"
    );
    assert!(
        !one_test_passed(&format!("{report}\ntest result: FAILED"), "unit"),
        "conflicting child summaries"
    );
}

#[test]
fn diagnostic_stderr_separates_opt_in_and_channel_pressure() {
    if std::env::var_os("WT_TEST_DIAGNOSTIC_CHILD").is_some() {
        let (tx, mut rx) = tokio::sync::mpsc::channel(1);
        let sink = Some(tx);
        for level in [crate::LogLevel::Warn, crate::LogLevel::Error] {
            crate::runtime_events::emit_log(
                &sink,
                crate::LogText::Redacted,
                level,
                format_args!("sample"),
                Some("s"),
                Some("p"),
                Some(9),
            );
        }
        assert_eq!(rx.try_recv().unwrap().msg, "native warning (redacted)");
        assert!(matches!(
            rx.try_recv(),
            Err(tokio::sync::mpsc::error::TryRecvError::Empty)
        ));
        crate::runtime_events::report_channel_closed("sample");
        return;
    }
    for enabled in [false, true] {
        let stderr = diagnostic_child(enabled);
        let lines: Vec<_> = stderr
            .lines()
            .filter(|l| l.starts_with("webtransport-native: "))
            .collect();
        let dropped = "webtransport-native: log event dropped (queue full or closed)";
        if enabled {
            assert_eq!(
                lines,
                [
                    "webtransport-native: [warn] sample session=s peer=p:9",
                    "webtransport-native: [error] sample session=s peer=p:9",
                    dropped,
                    "webtransport-native: sample channel closed (expected)"
                ]
            );
        } else {
            assert_eq!(lines, ["webtransport-native: [error]", dropped]);
        }
    }
}

/// A storm of failed handshakes logs an error event each. Without the opt-in
/// switch stderr gets the first bare line only; with it, every event's text.
#[test]
fn an_error_storm_prints_one_bare_line_until_the_summary_is_due() {
    if std::env::var_os("WT_TEST_DIAGNOSTIC_CHILD").is_some() {
        for _ in 0..5 {
            crate::runtime_events::emit_log(
                &None,
                crate::LogText::Redacted,
                crate::LogLevel::Error,
                format_args!("session accept failed"),
                None,
                None,
                None,
            );
        }
        return;
    }
    for enabled in [false, true] {
        let stderr = diagnostic_child(enabled);
        let lines: Vec<_> = stderr
            .lines()
            .filter(|l| l.starts_with("webtransport-native: [error]"))
            .collect();
        if enabled {
            assert_eq!(
                lines,
                ["webtransport-native: [error] session accept failed"; 5]
            );
        } else {
            assert_eq!(lines, ["webtransport-native: [error]"]);
        }
    }
}

/// Runs a test of this binary with a stderr whose reader is already gone, as
/// when the host's log pipe closed. `eprintln!` panics there.
#[cfg(unix)]
fn passes_with_broken_stderr(test: &str) {
    let (reader, writer) = std::io::pipe().unwrap();
    drop(reader);
    let mut child = std::process::Command::new(std::env::current_exe().unwrap())
        .args([test, "--exact", "--nocapture"])
        .env("WT_TEST_DIAGNOSTIC_CHILD", "0")
        .stdout(std::process::Stdio::piped())
        .stderr(writer)
        .spawn()
        .unwrap();
    let deadline = std::time::Instant::now() + Duration::from_secs(20);
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break status;
        }
        if std::time::Instant::now() >= deadline {
            child.kill().unwrap();
            child.wait().unwrap();
            panic!("{test} did not finish with a broken stderr");
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    let output = std::io::read_to_string(child.stdout.take().unwrap()).unwrap();
    assert!(
        status.success() && output.contains("test result: ok. 1 passed"),
        "{test} fails once stderr is broken:\n{output}"
    );
}

#[cfg(unix)]
#[test]
fn panic_containment_and_teardown_survive_a_broken_stderr() {
    passes_with_broken_stderr(
        "panic_guard::panic_guard_reports_sync_and_task_failures_with_opt_in_detail",
    );
    passes_with_broken_stderr(
        "session::tests::registry_lifecycle::panic_watcher_isolates_live_sessions_by_scope",
    );
}
