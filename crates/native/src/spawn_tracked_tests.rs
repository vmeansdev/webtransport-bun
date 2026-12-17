use super::{
    abort_server_tasks, server_task_count, spawn_tracked, DropGuard, TaskKind,
    TEST_STALL_SESSION_EXIT_ONCE, TEST_STALL_STREAM_EXIT_ONCE,
};
use crate::panic_guard::PanicScope;
use crate::server_metrics::ServerMetrics;
use std::future::pending;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::Mutex;

/// Env-var stall/verbose seams are process-global; serialize those tests.
static ENV_LOCK: Mutex<()> = Mutex::const_new(());

async fn wait_for(predicate: impl Fn() -> bool) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(1);
    loop {
        if predicate() {
            return;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "condition timed out"
        );
        tokio::task::yield_now().await;
    }
}

fn reset_stall_flags() {
    TEST_STALL_SESSION_EXIT_ONCE.store(false, Ordering::SeqCst);
    TEST_STALL_STREAM_EXIT_ONCE.store(false, Ordering::SeqCst);
}

async fn lock_env() -> tokio::sync::MutexGuard<'static, ()> {
    ENV_LOCK.lock().await
}

fn clear_stall_env() {
    std::env::remove_var("WEBTRANSPORT_TEST_STALL_TRACKED_SESSION_EXIT");
    std::env::remove_var("WEBTRANSPORT_TEST_STALL_TRACKED_STREAM_EXIT");
    reset_stall_flags();
}

fn tracked_idle(metrics: &ServerMetrics, owners: &[u64]) -> bool {
    let outstanding = owners
        .iter()
        .map(|owner| server_task_count(*owner))
        .sum::<usize>()
        + metrics.session_tasks_active.load(Ordering::Relaxed) as usize
        + metrics.stream_tasks_active.load(Ordering::Relaxed) as usize;
    outstanding == 0
}

async fn noop_task() {}
async fn hang_task() {
    pending::<()>().await;
}
async fn panic_task() {
    panic!("tracked boom");
}

#[tokio::test(flavor = "current_thread")]
async fn server_scoped_tasks_are_counted_under_owner_id() {
    let _guard = lock_env().await;
    clear_stall_env();
    let metrics = Arc::new(ServerMetrics::default());
    spawn_tracked(
        Arc::clone(&metrics),
        41,
        TaskKind::Session,
        PanicScope::Server(41),
        hang_task(),
    );

    assert_eq!(server_task_count(41), 1);
    assert_eq!(metrics.session_tasks_active.load(Ordering::Relaxed), 1);

    assert_eq!(abort_server_tasks(41), 1);
    wait_for(|| tracked_idle(&metrics, &[41])).await;
}

/// The accept loop outlives every session it admits, so counting it as a
/// session task pinned `sessionTasksActive` at 1 for the life of the server
/// and made "all sessions drained" unobservable.
#[tokio::test(flavor = "current_thread")]
async fn accept_tasks_are_counted_apart_from_session_tasks() {
    let _guard = lock_env().await;
    clear_stall_env();
    let metrics = Arc::new(ServerMetrics::default());
    spawn_tracked(
        Arc::clone(&metrics),
        43,
        TaskKind::Accept,
        PanicScope::Server(43),
        hang_task(),
    );

    assert_eq!(server_task_count(43), 1);
    assert_eq!(metrics.accept_tasks_active.load(Ordering::Relaxed), 1);
    assert_eq!(metrics.session_tasks_active.load(Ordering::Relaxed), 0);

    spawn_tracked(
        Arc::clone(&metrics),
        43,
        TaskKind::Session,
        PanicScope::Server(43),
        async {},
    );
    wait_for(|| {
        metrics.session_tasks_active.load(Ordering::Relaxed) == 0 && server_task_count(43) == 1
    })
    .await;
    assert_eq!(metrics.accept_tasks_active.load(Ordering::Relaxed), 1);

    assert_eq!(abort_server_tasks(43), 1);
    wait_for(|| {
        metrics.accept_tasks_active.load(Ordering::Relaxed) == 0 && server_task_count(43) == 0
    })
    .await;
}

#[tokio::test(flavor = "current_thread")]
async fn aborts_are_isolated_per_server_id() {
    let _guard = lock_env().await;
    clear_stall_env();
    let metrics_a = Arc::new(ServerMetrics::default());
    let metrics_b = Arc::new(ServerMetrics::default());
    spawn_tracked(
        Arc::clone(&metrics_a),
        7,
        TaskKind::Session,
        PanicScope::Server(7),
        hang_task(),
    );
    spawn_tracked(
        Arc::clone(&metrics_b),
        8,
        TaskKind::Session,
        PanicScope::Server(8),
        hang_task(),
    );

    assert_eq!(server_task_count(7), 1);
    assert_eq!(server_task_count(8), 1);
    assert_eq!(abort_server_tasks(7), 1);
    wait_for(|| tracked_idle(&metrics_a, &[7]) as u8 + (server_task_count(8) == 1) as u8 == 2)
        .await;
    assert_eq!(metrics_b.session_tasks_active.load(Ordering::Relaxed), 1);

    assert_eq!(abort_server_tasks(8), 1);
    wait_for(|| tracked_idle(&metrics_b, &[8])).await;
}

#[tokio::test(flavor = "current_thread")]
async fn stream_and_session_tasks_complete_and_decrement_gauges() {
    let _guard = lock_env().await;
    clear_stall_env();
    let metrics = Arc::new(ServerMetrics::default());
    spawn_tracked(
        Arc::clone(&metrics),
        91,
        TaskKind::Stream,
        PanicScope::LogOnly,
        noop_task(),
    );
    spawn_tracked(
        Arc::clone(&metrics),
        92,
        TaskKind::Session,
        PanicScope::LogOnly,
        noop_task(),
    );

    wait_for(|| tracked_idle(&metrics, &[91, 92])).await;
    assert_eq!(abort_server_tasks(91), 0);
}

#[tokio::test(flavor = "current_thread")]
async fn panicked_tasks_release_gauges_and_abort_handles() {
    let _guard = lock_env().await;
    clear_stall_env();
    std::env::remove_var("WEBTRANSPORT_VERBOSE_PANICS");
    let metrics = Arc::new(ServerMetrics::default());

    spawn_tracked(
        Arc::clone(&metrics),
        93,
        TaskKind::Stream,
        PanicScope::LogOnly,
        panic_task(),
    );
    spawn_tracked(
        Arc::clone(&metrics),
        94,
        TaskKind::Session,
        PanicScope::Session("missing-session".into()),
        panic_task(),
    );
    spawn_tracked(
        Arc::clone(&metrics),
        95,
        TaskKind::Stream,
        PanicScope::Server(95),
        panic_task(),
    );

    wait_for(|| tracked_idle(&metrics, &[93, 94, 95])).await;
}

#[tokio::test(flavor = "current_thread")]
async fn panic_diagnostics_include_details_only_when_enabled() {
    let Ok(flag) = std::env::var("WT_TEST_DIAGNOSTIC_CHILD") else {
        for verbose in [false, true] {
            let stderr = crate::lib_tests::diagnostic_child(verbose);
            let reports: Vec<_> = stderr
                .lines()
                .filter(|line| line.starts_with("webtransport-native: QUIC task panicked"))
                .collect();
            assert_eq!(reports.len(), 1, "{stderr}");
            if verbose {
                assert!(
                    reports[0].starts_with("webtransport-native: QUIC task panicked (contained): ")
                );
                assert!(reports[0].contains("tracked boom"));
            } else {
                assert_eq!(
                    reports[0],
                    "webtransport-native: QUIC task panicked (contained)"
                );
            }
        }
        return;
    };
    clear_stall_env();
    std::env::set_var("WEBTRANSPORT_VERBOSE_PANICS", flag);
    let metrics = Arc::new(ServerMetrics::default());
    spawn_tracked(
        Arc::clone(&metrics),
        96,
        TaskKind::Session,
        PanicScope::LogOnly,
        panic_task(),
    );
    wait_for(|| tracked_idle(&metrics, &[96])).await;
}

#[tokio::test(flavor = "current_thread")]
async fn stall_exit_second_claim_returns_immediately() {
    let _guard = lock_env().await;
    reset_stall_flags();
    let metrics = Arc::new(ServerMetrics::default());
    std::env::remove_var("WEBTRANSPORT_TEST_STALL_TRACKED_SESSION_EXIT");
    std::env::set_var("WEBTRANSPORT_TEST_STALL_TRACKED_STREAM_EXIT", "1");

    spawn_tracked(
        Arc::clone(&metrics),
        97,
        TaskKind::Stream,
        PanicScope::LogOnly,
        noop_task(),
    );
    wait_for(|| TEST_STALL_STREAM_EXIT_ONCE.load(Ordering::SeqCst) && server_task_count(97) == 1)
        .await;

    spawn_tracked(
        Arc::clone(&metrics),
        1097,
        TaskKind::Stream,
        PanicScope::LogOnly,
        noop_task(),
    );
    wait_for(|| server_task_count(1097) == 0).await;
    assert_eq!(metrics.stream_tasks_active.load(Ordering::Relaxed), 1);

    assert_eq!(abort_server_tasks(97), 1);
    wait_for(|| tracked_idle(&metrics, &[97])).await;

    std::env::remove_var("WEBTRANSPORT_TEST_STALL_TRACKED_STREAM_EXIT");
    reset_stall_flags();
}

#[tokio::test(flavor = "current_thread")]
async fn stall_session_exit_enters_sleep_then_abort() {
    let _guard = lock_env().await;
    reset_stall_flags();
    std::env::remove_var("WEBTRANSPORT_TEST_STALL_TRACKED_STREAM_EXIT");
    let metrics = Arc::new(ServerMetrics::default());
    std::env::set_var("WEBTRANSPORT_TEST_STALL_TRACKED_SESSION_EXIT", "1");

    spawn_tracked(
        Arc::clone(&metrics),
        98,
        TaskKind::Session,
        PanicScope::LogOnly,
        noop_task(),
    );
    wait_for(|| TEST_STALL_SESSION_EXIT_ONCE.load(Ordering::SeqCst) && server_task_count(98) == 1)
        .await;

    assert_eq!(abort_server_tasks(98), 1);
    wait_for(|| tracked_idle(&metrics, &[98])).await;

    std::env::remove_var("WEBTRANSPORT_TEST_STALL_TRACKED_SESSION_EXIT");
    reset_stall_flags();
}

#[test]
fn abort_unknown_server_returns_zero() {
    assert_eq!(abort_server_tasks(u64::MAX - 11), 0);
    assert_eq!(server_task_count(u64::MAX - 11), 0);
}

#[test]
fn drop_guard_releases_exactly_one_slot_unless_the_callback_was_taken() {
    use std::sync::atomic::AtomicUsize;
    let slots = Arc::new(AtomicUsize::new(2));
    let make = || {
        let slots = Arc::clone(&slots);
        DropGuard::new(move || {
            slots.fetch_sub(1, Ordering::SeqCst);
        })
    };
    let armed = make();
    let mut transferred = make();
    assert_eq!(slots.load(Ordering::SeqCst), 2);
    drop(armed);
    assert_eq!(
        slots.load(Ordering::SeqCst),
        1,
        "armed guard must release once"
    );
    let release = transferred.f.take().expect("installed callback");
    drop(transferred);
    assert_eq!(
        slots.load(Ordering::SeqCst),
        1,
        "empty guard cannot release the transferred slot"
    );
    release();
    assert_eq!(slots.load(Ordering::SeqCst), 0);
}

#[test]
fn drop_guard_only_calls_the_installed_callback() {
    let source = include_str!("spawn_tracked.rs");
    let file = syn::parse_file(source).unwrap();
    let expected: syn::ItemImpl = syn::parse_quote! {
        impl Drop for DropGuard {
            fn drop(&mut self) {
                if let Some(f) = self.f.take() { f(); }
            }
        }
    };
    assert!(
        file.items.contains(&syn::Item::Impl(expected)),
        "DropGuard must have no other drop effects"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn panic_conn_scope_closes_connection() {
    let _guard = lock_env().await;
    clear_stall_env();
    use crate::client::insecure_loopback_client_config;
    use crate::limits::Limits;
    use crate::rate_limit::RateLimits;
    use crate::server_spawn::{spawn_server_instance, ShutdownOnDrop};
    use crate::server_tls::build_default_dev_resolver;
    use crate::SessionEvent;

    let server_id = u64::MAX - 41;
    let metrics = Arc::new(ServerMetrics::default());
    let (session_tx, mut session_rx) = tokio::sync::mpsc::channel(4);
    let (shutdown_tx, port) = spawn_server_instance(
        server_id,
        Arc::clone(&metrics),
        &Limits::default(),
        &RateLimits::default(),
        "127.0.0.1",
        0,
        &Some(session_tx),
        &None,
        build_default_dev_resolver().expect("resolver"),
        crate::client::CongestionControlMode::Default,
        false,
        false,
        false,
        0,
        crate::server_spawn::BindOptions::default(),
        3,
    )
    .expect("server start");
    let _shutdown = ShutdownOnDrop(Some(shutdown_tx));

    let client_cfg = insecure_loopback_client_config().expect("client cfg");
    let endpoint = wtransport::Endpoint::client(client_cfg).expect("client endpoint");
    let url = format!("https://127.0.0.1:{}/", port);
    let client_conn = endpoint.connect(url).await.expect("connect");
    let event = tokio::time::timeout(Duration::from_secs(5), session_rx.recv())
        .await
        .expect("accept timeout")
        .expect("session event");
    assert!(matches!(event, SessionEvent::Accepted(_)));

    let tracked_metrics = Arc::new(ServerMetrics::default());
    spawn_tracked(
        Arc::clone(&tracked_metrics),
        99,
        TaskKind::Stream,
        PanicScope::Conn(client_conn.clone()),
        panic_task(),
    );

    wait_for(|| tracked_idle(&tracked_metrics, &[99])).await;

    let closed = tokio::time::timeout(Duration::from_secs(2), client_conn.closed())
        .await
        .expect("connection close timeout");
    assert!(matches!(
        closed,
        wtransport::error::ConnectionError::LocallyClosed
    ));
    drop(_shutdown);
}

/// One connection's panic ends that session, tells JavaScript once and leaves
/// the server's other sessions and its gauges alone.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_panicking_connection_ends_alone_at_every_stage() {
    use crate::client::insecure_loopback_client_config;
    use crate::server_spawn::{spawn_server_instance, ShutdownOnDrop};
    use crate::SessionEvent;

    let _guard = lock_env().await;
    clear_stall_env();
    let bound = Duration::from_secs(5);
    for (stage, server_id) in [
        ("reserved", u64::MAX - 61),
        ("streams", u64::MAX - 62),
        ("receive", u64::MAX - 63),
    ] {
        let metrics = Arc::new(ServerMetrics::default());
        let (session_tx, mut events) = tokio::sync::mpsc::channel(8);
        let (shutdown_tx, port) = spawn_server_instance(
            server_id,
            Arc::clone(&metrics),
            &crate::limits::Limits::default(),
            &crate::rate_limit::RateLimits::default(),
            "127.0.0.1",
            0,
            &Some(session_tx),
            &None,
            crate::server_tls::build_default_dev_resolver().expect("resolver"),
            crate::client::CongestionControlMode::Default,
            false,
            false,
            false,
            0,
            crate::server_spawn::BindOptions::default(),
            1,
        )
        .expect("server start");
        let _shutdown = ShutdownOnDrop(Some(shutdown_tx));
        let endpoint =
            wtransport::Endpoint::client(insecure_loopback_client_config().expect("client cfg"))
                .expect("client endpoint");
        let url = format!("https://127.0.0.1:{port}/");
        let survivor = tokio::time::timeout(bound, endpoint.connect(&url))
            .await
            .expect("survivor connects in time")
            .expect("survivor connects");
        let accepted = tokio::time::timeout(bound, events.recv()).await;
        let Ok(Some(SessionEvent::Accepted(survivor_info))) = accepted else {
            panic!("{stage}: expected the survivor, got {accepted:?}");
        };

        crate::panic_guard::PANIC_POINTS
            .lock()
            .unwrap()
            .push((server_id, stage));
        let doomed = tokio::time::timeout(bound, endpoint.connect(&url))
            .await
            .unwrap_or_else(|_| panic!("{stage}: the doomed connect must settle"));
        if stage == "reserved" {
            assert!(doomed.is_err(), "{stage}: no session was accepted");
        } else {
            let doomed = doomed.expect("accepted before the panic");
            tokio::time::timeout(bound, doomed.closed())
                .await
                .unwrap_or_else(|_| panic!("{stage}: the peer must see the close"));
            let event = tokio::time::timeout(bound, events.recv()).await;
            let Ok(Some(SessionEvent::Accepted(doomed_info))) = event else {
                panic!("{stage}: expected the doomed session, got {event:?}");
            };
            let event = tokio::time::timeout(bound, events.recv()).await;
            let Ok(Some(SessionEvent::Closed { id, .. })) = event else {
                panic!("{stage}: JavaScript must hear the session ended, got {event:?}");
            };
            assert_eq!(
                id, doomed_info.id,
                "{stage}: only the panicking session ends"
            );
        }
        wait_for(|| metrics.sessions_active.load(Ordering::SeqCst) == 1).await;
        wait_for(|| metrics.handshakes_in_flight.load(Ordering::SeqCst) == 0).await;
        assert!(
            crate::session_registry::get(&survivor_info.id).is_some(),
            "{stage}: the other session must survive"
        );
        assert!(events.try_recv().is_err(), "{stage}: no further event");
        drop(survivor);
    }
}
