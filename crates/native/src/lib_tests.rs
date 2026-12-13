//! Unit tests for crate-root runtimes, knobs, TSFN/channel reporting, discard drains, and session counters.

use super::{
    parse_server_udp_send_buffer_bytes, parse_server_worker_threads, parse_stderr_warnings,
    report_channel_failure, report_tsfn_status, run_bounded_discard, runtime_worker_count,
    send_startup_result, SessionCounters, CHANNEL_DELIVERY_FAILURE_COUNT, CLIENT_RUNTIME,
    DEFAULT_SERVER_WORKER_THREADS, DISCARD_DRAIN_CONCURRENCY, RUNTIME, TSFN_DELIVERY_FAILURE_COUNT,
};
use crate::server_metrics::ServerMetrics;
use crate::session_registry::StreamDiscardState;
use std::collections::HashSet;
use std::sync::atomic::Ordering;
use std::sync::Arc;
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
    let mut child = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", test.name().unwrap()])
        .env_remove(KEY)
        .spawn()
        .unwrap();
    let deadline = std::time::Instant::now() + Duration::from_secs(20);
    loop {
        if let Some(status) = child.try_wait().unwrap() {
            assert!(status.success(), "default server runtime child failed");
            return true;
        }
        if std::time::Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("default server runtime child timed out");
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn server_runtime_has_two_workers() {
    if isolated_default_worker_test() {
        return;
    }
    assert_eq!(
        RUNTIME.metrics().num_workers(),
        2,
        "server runtime must keep two workers; at one it drops 80-95% of \
         datagrams under sustained load"
    );
    assert_eq!(runtime_worker_count(), 2);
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
        RUNTIME.spawn(async move {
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
    assert_eq!(CLIENT_RUNTIME.metrics().num_workers(), 1);
}

#[test]
fn report_tsfn_status_counts_failures_only() {
    TSFN_DELIVERY_FAILURE_COUNT.store(0, Ordering::Relaxed);
    report_tsfn_status("test", napi::Status::Ok);
    assert_eq!(TSFN_DELIVERY_FAILURE_COUNT.load(Ordering::Relaxed), 0);
    report_tsfn_status("test", napi::Status::QueueFull);
    assert_eq!(TSFN_DELIVERY_FAILURE_COUNT.load(Ordering::Relaxed), 1);
    report_tsfn_status("test", napi::Status::Closing);
    assert_eq!(TSFN_DELIVERY_FAILURE_COUNT.load(Ordering::Relaxed), 2);
}

#[test]
fn a_callback_refused_because_its_environment_is_closing_is_reported_only_on_request() {
    // A worker torn down with a live session refuses every queued callback
    // with Closing: an expected teardown, so the application's stderr stays
    // quiet unless expected closes are asked for. Any other status is printed.
    assert_eq!(
        crate::tsfn_status_message("on_closed", napi::Status::Closing, false),
        None
    );
    assert_eq!(
        crate::tsfn_status_message("on_closed", napi::Status::Closing, true).as_deref(),
        Some(
            "webtransport-native: on_closed callback not delivered: environment closing (expected)"
        )
    );
    assert_eq!(
        crate::tsfn_status_message("on_closed", napi::Status::QueueFull, false).as_deref(),
        Some("webtransport-native: on_closed callback delivery failed: QueueFull")
    );
    assert_eq!(
        crate::tsfn_status_message("on_closed", napi::Status::Ok, true),
        None
    );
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

    run_bounded_discard(
        permits,
        discard.clone(),
        Duration::from_secs(60),
        std::future::ready(Err("E_STREAM_RESET".to_string())),
    )
    .await;

    assert_eq!(discard.completed(), 0);
    assert_eq!(discard.error().as_deref(), Some("E_STREAM_RESET"));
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
    assert_eq!(parse_server_worker_threads(Some("8")), Ok(8));
}

#[test]
fn server_worker_threads_out_of_range_values_are_refused() {
    assert!(parse_server_worker_threads(Some("0")).is_err());
    assert!(parse_server_worker_threads(Some("9")).is_err());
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

// These process-wide switches are cached on first use. Isolate both settings
// without changing the environment of any concurrent test.
pub(crate) fn diagnostic_child(enabled: bool) -> String {
    use std::process::{Command, Stdio};
    let flag = if enabled { "1" } else { "0" };
    let mut child = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            std::thread::current().name().unwrap(),
            "--nocapture",
        ])
        .env("WT_TEST_DIAGNOSTIC_CHILD", flag)
        .env("WEBTRANSPORT_NATIVE_SEND_PATH_DIAGNOSTICS", flag)
        .env("WEBTRANSPORT_NATIVE_STDERR_WARNINGS", flag)
        .env("WEBTRANSPORT_LOG_EXPECTED_CHANNEL_CLOSES", flag)
        .env(
            "WEBTRANSPORT_PACER_NICE",
            if enabled { "typo" } else { "0" },
        )
        .env_remove("WEBTRANSPORT_PACER_SCHED")
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let deadline = std::time::Instant::now() + Duration::from_secs(15);
    while child.try_wait().unwrap().is_none() {
        if std::time::Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("diagnostic child timed out");
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let output = child.wait_with_output().unwrap();
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(output.status.success(), "{stderr}");
    stderr
}

#[test]
fn diagnostic_stderr_separates_opt_in_and_channel_pressure() {
    if std::env::var_os("WT_TEST_DIAGNOSTIC_CHILD").is_some() {
        let (tx, mut rx) = tokio::sync::mpsc::channel(1);
        let sink = Some(tx);
        for level in ["warn", "error"] {
            crate::runtime_events::emit_log(
                &sink,
                true,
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
