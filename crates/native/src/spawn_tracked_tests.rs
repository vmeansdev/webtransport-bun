use super::{DropGuard, STALL_NEXT_EXIT, TaskKind, spawn_tracked};
use crate::panic_guard::PanicScope;
use crate::server_metrics::ServerMetrics;
use std::future::pending;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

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

fn tracked_idle(metrics: &ServerMetrics, owners: &[u64]) -> bool {
    let outstanding = owners
        .iter()
        .map(|owner| crate::engine::for_tests().tasks.server_task_count(*owner))
        .sum::<usize>()
        + metrics.session_tasks_active.load(Ordering::Relaxed) as usize
        + metrics.stream_tasks_active.load(Ordering::Relaxed) as usize;
    outstanding == 0
}

fn noop_task() -> impl Future<Output = ()> {
    std::future::ready(())
}
async fn hang_task() {
    pending::<()>().await;
}
/// Panics on its first poll, inside the tracked task.
fn panic_task() -> impl Future<Output = ()> {
    std::future::poll_fn(|_| panic!("tracked boom"))
}

#[tokio::test(flavor = "current_thread")]
async fn server_scoped_tasks_are_counted_under_owner_id() {
    let metrics = Arc::new(ServerMetrics::default());
    spawn_tracked(
        std::sync::Arc::clone(crate::engine::for_tests()),
        Arc::clone(&metrics),
        41,
        TaskKind::Session,
        PanicScope::server_for_tests(41),
        hang_task(),
    );

    assert_eq!(crate::engine::for_tests().tasks.server_task_count(41), 1);
    assert_eq!(metrics.session_tasks_active.load(Ordering::Relaxed), 1);

    assert_eq!(crate::engine::for_tests().tasks.abort_server_tasks(41), 1);
    wait_for(|| tracked_idle(&metrics, &[41])).await;
}

/// The accept loop outlives every session it admits, so counting it as a
/// session task pinned `sessionTasksActive` at 1 for the life of the server
/// and made "all sessions drained" unobservable.
#[tokio::test(flavor = "current_thread")]
async fn accept_tasks_are_counted_apart_from_session_tasks() {
    let metrics = Arc::new(ServerMetrics::default());
    spawn_tracked(
        std::sync::Arc::clone(crate::engine::for_tests()),
        Arc::clone(&metrics),
        43,
        TaskKind::Accept,
        PanicScope::server_for_tests(43),
        hang_task(),
    );

    assert_eq!(crate::engine::for_tests().tasks.server_task_count(43), 1);
    assert_eq!(metrics.accept_tasks_active.load(Ordering::Relaxed), 1);
    assert_eq!(metrics.session_tasks_active.load(Ordering::Relaxed), 0);

    spawn_tracked(
        std::sync::Arc::clone(crate::engine::for_tests()),
        Arc::clone(&metrics),
        43,
        TaskKind::Session,
        PanicScope::server_for_tests(43),
        async {},
    );
    wait_for(|| {
        metrics.session_tasks_active.load(Ordering::Relaxed) == 0
            && crate::engine::for_tests().tasks.server_task_count(43) == 1
    })
    .await;
    assert_eq!(metrics.accept_tasks_active.load(Ordering::Relaxed), 1);

    assert_eq!(crate::engine::for_tests().tasks.abort_server_tasks(43), 1);
    wait_for(|| {
        metrics.accept_tasks_active.load(Ordering::Relaxed) == 0
            && crate::engine::for_tests().tasks.server_task_count(43) == 0
    })
    .await;
}

#[tokio::test(flavor = "current_thread")]
async fn aborts_are_isolated_per_server_id() {
    let metrics_a = Arc::new(ServerMetrics::default());
    let metrics_b = Arc::new(ServerMetrics::default());
    spawn_tracked(
        std::sync::Arc::clone(crate::engine::for_tests()),
        Arc::clone(&metrics_a),
        7,
        TaskKind::Session,
        PanicScope::server_for_tests(7),
        hang_task(),
    );
    spawn_tracked(
        std::sync::Arc::clone(crate::engine::for_tests()),
        Arc::clone(&metrics_b),
        8,
        TaskKind::Session,
        PanicScope::server_for_tests(8),
        hang_task(),
    );

    assert_eq!(crate::engine::for_tests().tasks.server_task_count(7), 1);
    assert_eq!(crate::engine::for_tests().tasks.server_task_count(8), 1);
    assert_eq!(crate::engine::for_tests().tasks.abort_server_tasks(7), 1);
    wait_for(|| {
        tracked_idle(&metrics_a, &[7]) as u8
            + (crate::engine::for_tests().tasks.server_task_count(8) == 1) as u8
            == 2
    })
    .await;
    assert_eq!(metrics_b.session_tasks_active.load(Ordering::Relaxed), 1);

    assert_eq!(crate::engine::for_tests().tasks.abort_server_tasks(8), 1);
    wait_for(|| tracked_idle(&metrics_b, &[8])).await;
}

#[tokio::test(flavor = "current_thread")]
async fn stream_and_session_tasks_complete_and_decrement_gauges() {
    let metrics = Arc::new(ServerMetrics::default());
    spawn_tracked(
        std::sync::Arc::clone(crate::engine::for_tests()),
        Arc::clone(&metrics),
        91,
        TaskKind::Stream,
        PanicScope::LogOnly,
        noop_task(),
    );
    spawn_tracked(
        std::sync::Arc::clone(crate::engine::for_tests()),
        Arc::clone(&metrics),
        92,
        TaskKind::Session,
        PanicScope::LogOnly,
        noop_task(),
    );

    wait_for(|| tracked_idle(&metrics, &[91, 92])).await;
    assert_eq!(crate::engine::for_tests().tasks.abort_server_tasks(91), 0);
}

#[tokio::test(flavor = "current_thread")]
async fn panicked_tasks_release_gauges_and_abort_handles() {
    let metrics = Arc::new(ServerMetrics::default());
    spawn_tracked(
        std::sync::Arc::clone(crate::engine::for_tests()),
        Arc::clone(&metrics),
        93,
        TaskKind::Stream,
        PanicScope::LogOnly,
        panic_task(),
    );
    spawn_tracked(
        std::sync::Arc::clone(crate::engine::for_tests()),
        Arc::clone(&metrics),
        94,
        TaskKind::Session,
        PanicScope::session_for_tests("missing-session"),
        panic_task(),
    );
    spawn_tracked(
        std::sync::Arc::clone(crate::engine::for_tests()),
        Arc::clone(&metrics),
        95,
        TaskKind::Stream,
        PanicScope::server_for_tests(95),
        panic_task(),
    );

    wait_for(|| tracked_idle(&metrics, &[93, 94, 95])).await;
}

#[tokio::test(flavor = "current_thread")]
async fn panic_diagnostics_include_details_only_when_enabled() {
    if std::env::var_os("WT_TEST_DIAGNOSTIC_CHILD").is_none() {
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
    }
    let metrics = Arc::new(ServerMetrics::default());
    spawn_tracked(
        std::sync::Arc::clone(crate::engine::for_tests()),
        Arc::clone(&metrics),
        96,
        TaskKind::Session,
        PanicScope::LogOnly,
        panic_task(),
    );
    wait_for(|| tracked_idle(&metrics, &[96])).await;
}

/// Holds the next task of `owner` in its exit once its body has finished.
async fn spawn_stalled(metrics: &Arc<ServerMetrics>, owner: u64, kind: TaskKind) {
    STALL_NEXT_EXIT.lock().unwrap().insert(owner);
    spawn_tracked(
        std::sync::Arc::clone(crate::engine::for_tests()),
        Arc::clone(metrics),
        owner,
        kind,
        PanicScope::LogOnly,
        noop_task(),
    );
    wait_for(|| !STALL_NEXT_EXIT.lock().unwrap().contains(&owner)).await;
    assert_eq!(crate::engine::for_tests().tasks.server_task_count(owner), 1);
}

#[tokio::test(flavor = "current_thread")]
async fn a_task_stalled_in_its_exit_holds_back_only_itself() {
    let metrics = Arc::new(ServerMetrics::default());
    spawn_stalled(&metrics, 97, TaskKind::Stream).await;

    spawn_tracked(
        std::sync::Arc::clone(crate::engine::for_tests()),
        Arc::clone(&metrics),
        97,
        TaskKind::Stream,
        PanicScope::LogOnly,
        noop_task(),
    );
    assert_eq!(crate::engine::for_tests().tasks.server_task_count(97), 2);
    wait_for(|| crate::engine::for_tests().tasks.server_task_count(97) == 1).await;
    assert_eq!(metrics.stream_tasks_active.load(Ordering::Relaxed), 1);

    assert_eq!(crate::engine::for_tests().tasks.abort_server_tasks(97), 1);
    wait_for(|| tracked_idle(&metrics, &[97])).await;
}

#[tokio::test(flavor = "current_thread")]
async fn a_session_task_stalled_in_its_exit_can_be_aborted() {
    let metrics = Arc::new(ServerMetrics::default());
    spawn_stalled(&metrics, 98, TaskKind::Session).await;

    assert_eq!(crate::engine::for_tests().tasks.abort_server_tasks(98), 1);
    wait_for(|| tracked_idle(&metrics, &[98])).await;
}

#[test]
fn abort_unknown_server_returns_zero() {
    assert_eq!(
        crate::engine::for_tests()
            .tasks
            .abort_server_tasks(u64::MAX - 11),
        0
    );
    assert_eq!(
        crate::engine::for_tests()
            .tasks
            .server_task_count(u64::MAX - 11),
        0
    );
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
    use crate::SessionEvent;
    use crate::client::insecure_loopback_client_config;
    use crate::server_spawn::{ShutdownOnDrop, spawn_server_instance};
    use crate::server_tls::build_default_dev_resolver;

    let server_id = u64::MAX - 41;
    let metrics = Arc::new(ServerMetrics::default());
    let (session_tx, mut session_rx) = tokio::sync::mpsc::channel(4);
    let (shutdown_tx, port) = spawn_server_instance(crate::server_spawn::ServerSpawn {
        engine: std::sync::Arc::clone(crate::engine::for_tests()),
        session_tx: Some(session_tx),
        ..crate::server_spawn::ServerSpawn::local(
            server_id,
            Arc::clone(&metrics),
            build_default_dev_resolver().expect("resolver"),
        )
    })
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
        std::sync::Arc::clone(crate::engine::for_tests()),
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
    use crate::SessionEvent;
    use crate::client::insecure_loopback_client_config;
    use crate::server_spawn::{ShutdownOnDrop, spawn_server_instance};

    let bound = Duration::from_secs(5);
    for (stage, server_id) in [
        ("reserved", u64::MAX - 61),
        ("streams", u64::MAX - 62),
        ("receive", u64::MAX - 63),
    ] {
        let metrics = Arc::new(ServerMetrics::default());
        let (session_tx, mut events) = tokio::sync::mpsc::channel(8);
        let (shutdown_tx, port) = spawn_server_instance(crate::server_spawn::ServerSpawn {
            engine: std::sync::Arc::clone(crate::engine::for_tests()),
            session_tx: Some(session_tx),
            ..crate::server_spawn::ServerSpawn::local(
                server_id,
                Arc::clone(&metrics),
                crate::server_tls::build_default_dev_resolver().expect("resolver"),
            )
        })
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

        // Accepted is published before the stream and receive tasks start.
        // Observe the survivor past both injection sites before arming either.
        survivor.send_datagram(b"ready").expect("survivor sends");
        wait_for(|| metrics.datagrams_in.load(Ordering::Relaxed) == 1).await;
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
            // The close can overtake the connect's own completion: either way
            // the peer is told the session ended because of the panic.
            let closed = match doomed {
                Ok(doomed) => tokio::time::timeout(bound, doomed.closed())
                    .await
                    .unwrap_or_else(|_| panic!("{stage}: the peer must see the close")),
                Err(wtransport::error::ConnectingError::ConnectionError(error)) => error,
                Err(other) => panic!("{stage}: the session must open, got {other:?}"),
            };
            let wtransport::error::ConnectionError::ApplicationClosed(close) = closed else {
                panic!("{stage}: expected the panic close, got {closed:?}");
            };
            assert_eq!(close.reason(), b"panic teardown", "{stage}");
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
        // A reap leaves the registry before its session task gives back the
        // gauge, so checking survival on every poll reports a wrongly closed
        // survivor as such, not as a gauge that never settles.
        let survives = || {
            assert!(
                crate::session_registry::for_tests()
                    .get(&survivor_info.id)
                    .is_some(),
                "{stage}: the other session must survive"
            );
        };
        wait_for(|| {
            survives();
            metrics.sessions_active.load(Ordering::SeqCst) == 1
        })
        .await;
        wait_for(|| {
            survives();
            metrics.handshakes_in_flight.load(Ordering::SeqCst) == 0
        })
        .await;
        survives();
        assert!(events.try_recv().is_err(), "{stage}: no further event");
        drop(survivor);
    }
}

/// A panic inside quinn poisons the connection's mutex, so the session's
/// teardown close and its eviction read panic too, while the first panic
/// unwinds. Both are contained: the process survives, JavaScript hears the
/// session ended and its counters are released. A panic escaping that drop
/// would abort the process, so the scenario runs in a child.
#[test]
fn a_teardown_whose_quinn_calls_panic_still_releases_the_session() {
    const CHILD: &str = "WT_TEARDOWN_PANIC_CHILD";
    if std::env::var_os(CHILD).is_none() {
        let mut command = std::process::Command::new(std::env::current_exe().unwrap());
        command.env(CHILD, "1");
        let name = std::thread::current().name().unwrap().to_owned();
        // Only the child's status is reported: its stderr holds the abort
        // message, which the mutation runner reads as an abort of this test.
        crate::lib_tests::run_exact_child(command, &name, Duration::from_secs(30)).unwrap_or_else(
            |reason| {
                let status = reason
                    .split_once("): ")
                    .map_or(reason.as_str(), |(head, _)| head);
                panic!("a panicking teardown took the process down: {status})")
            },
        );
        return;
    }
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap()
        .block_on(teardown_with_panicking_quinn_calls());
}

async fn teardown_with_panicking_quinn_calls() {
    use crate::SessionEvent;
    use crate::client::insecure_loopback_client_config;
    use crate::server_spawn::{ShutdownOnDrop, spawn_server_instance};

    let bound = Duration::from_secs(5);
    let server_id = u64::MAX - 64;
    let metrics = Arc::new(ServerMetrics::default());
    let (session_tx, mut events) = tokio::sync::mpsc::channel(8);
    let (shutdown_tx, port) = spawn_server_instance(crate::server_spawn::ServerSpawn {
        engine: std::sync::Arc::clone(crate::engine::for_tests()),
        session_tx: Some(session_tx),
        ..crate::server_spawn::ServerSpawn::local(
            server_id,
            Arc::clone(&metrics),
            crate::server_tls::build_default_dev_resolver().expect("resolver"),
        )
    })
    .expect("server start");
    let _shutdown = ShutdownOnDrop(Some(shutdown_tx));
    let endpoint =
        wtransport::Endpoint::client(insecure_loopback_client_config().expect("client cfg"))
            .expect("client endpoint");
    crate::panic_guard::PANIC_POINTS.lock().unwrap().extend([
        (server_id, "receive"),
        (server_id, "teardown close"),
        (server_id, "teardown stats"),
    ]);
    let doomed = tokio::time::timeout(
        bound,
        endpoint.connect(&format!("https://127.0.0.1:{port}/")),
    )
    .await
    .expect("the connect settles");
    let event = tokio::time::timeout(bound, events.recv()).await;
    let Ok(Some(SessionEvent::Accepted(accepted))) = event else {
        panic!("expected the session, got {event:?}");
    };
    let event = tokio::time::timeout(bound, events.recv()).await;
    let Ok(Some(SessionEvent::Closed { id, .. })) = event else {
        panic!("JavaScript must hear the session ended, got {event:?}");
    };
    assert_eq!(id, accepted.id);
    let deadline = tokio::time::Instant::now() + bound;
    while metrics.sessions_active.load(Ordering::SeqCst) != 0 {
        assert!(
            tokio::time::Instant::now() < deadline,
            "the panicked session kept its counters"
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert!(
        crate::panic_guard::PANIC_POINTS
            .lock()
            .unwrap()
            .iter()
            .all(|(owner, _)| *owner != server_id),
        "both teardown calls panicked"
    );
    drop(doomed);
}

/// Either switch prints a contained panic's payload, whichever spawn ran the
/// task: the server's `debug` option, and `WEBTRANSPORT_VERBOSE_PANICS=1`.
/// Both are process-wide, so each runs in a child.
#[test]
fn either_verbosity_switch_prints_the_payload_for_both_spawns() {
    const CHILD: &str = "WT_PANIC_SWITCH_CHILD";
    if let Ok(mode) = std::env::var(CHILD) {
        crate::panic_guard::set_panic_log_verbose(mode == "debug");
        // Observe only the containment reports, not the default panic hook.
        std::panic::set_hook(Box::new(|_| {}));
        tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .start_paused(true)
            .build()
            .unwrap()
            .block_on(async {
                crate::panic_guard::spawn_quic_task_scoped(PanicScope::LogOnly, async {
                    panic!("scoped-probe")
                });
                spawn_tracked(
                    std::sync::Arc::clone(crate::engine::for_tests()),
                    Arc::new(ServerMetrics::default()),
                    u64::MAX - 65,
                    TaskKind::Stream,
                    PanicScope::LogOnly,
                    async { panic!("tracked-probe") },
                );
                // Paused time advances only once the tasks and watchers are idle.
                tokio::time::sleep(Duration::from_millis(1)).await;
            });
        return;
    }
    let name = std::thread::current().name().unwrap().to_owned();
    for (mode, env) in [("debug", "0"), ("env", "1")] {
        let mut command = std::process::Command::new(std::env::current_exe().unwrap());
        command
            .env(CHILD, mode)
            .env("WEBTRANSPORT_VERBOSE_PANICS", env);
        let stderr = crate::lib_tests::run_exact_child(command, &name, Duration::from_secs(15))
            .unwrap_or_else(|reason| panic!("{reason}"));
        for probe in ["scoped-probe", "tracked-probe"] {
            assert!(
                stderr.contains(probe),
                "{mode}: the {probe} payload was not printed: {stderr}"
            );
        }
    }
}
