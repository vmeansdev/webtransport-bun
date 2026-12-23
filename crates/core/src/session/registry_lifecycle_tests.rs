//! Ordered shutdown and cleanup of a real session registry entry.

use super::*;

// Give the test sole control of registry cleanup for this real connection.
// The native server's transport watcher still cleans up its own session ID.
fn register_for_close_test(session: &LoopbackSession, owner: u64) -> String {
    let id = format!("registry-{owner}-{}", session.id);
    let conn = crate::session_registry::for_tests()
        .get(&session.id)
        .expect("live session")
        .conn;
    crate::session_registry::for_tests().insert(
        id.clone(),
        owner,
        conn,
        Arc::clone(&session.metrics),
        crate::limits::Limits::default(),
        crate::session_registry::Arrival::Ordinary,
    );
    id
}

#[tokio::test]
async fn locally_closed_registry_entry_is_owned_until_transport_cleanup() {
    let owner = unique_registry_owner();
    tokio::time::timeout(Duration::from_secs(5), async {
        let session = start_loopback_session(unique_registry_owner()).await;
        let id = register_for_close_test(&session, owner);
        crate::session_registry::for_tests().close_session(&id, 7, "done");
        assert!(crate::session_registry::for_tests().get(&id).is_none());
        assert_eq!(
            crate::session_registry::for_tests().owner_entry_count(owner),
            1
        );
        crate::session_registry::for_tests().close_all_for_owner(owner, 3993, b"shutdown");
        crate::session_registry::for_tests()
            .wait_for_owner_closes(owner)
            .await;
        match session.conn.accept_bi().await.unwrap_err() {
            wtransport::error::ConnectionError::ApplicationClosed(close) => {
                assert_eq!(close.code().into_inner(), 7);
                assert_eq!(close.reason(), b"done");
            }
            other => panic!("expected application close, got {other:?}"),
        }
        crate::session_registry::for_tests().remove(&id);
        crate::session_registry::for_tests().close_session(&id, 9, "later");
        assert_eq!(
            crate::session_registry::for_tests().owner_entry_count(owner),
            0
        );
    })
    .await
    .expect("registry close and cleanup must finish");
}

#[tokio::test]
async fn endpoint_shutdown_claims_live_sessions_before_waiting_for_local_closes() {
    let owner = unique_registry_owner();
    tokio::time::timeout(Duration::from_secs(5), async {
        let session = start_loopback_session(unique_registry_owner()).await;
        let id = register_for_close_test(&session, owner);
        // The accept loop can observe the shutdown signal before the N-API
        // close call has finished its sweep. Give it the first turn.
        crate::session_registry::for_tests()
            .wait_for_owner_closes(owner)
            .await;
        assert!(crate::session_registry::for_tests().get(&id).is_none());
        crate::session_registry::for_tests().close_session(&id, 7, "too late");
        assert_eq!(
            crate::session_registry::for_tests().owner_entry_count(owner),
            0
        );
        match session.conn.closed().await {
            wtransport::error::ConnectionError::ApplicationClosed(close) => {
                assert_eq!(close.code().into_inner(), 3993);
                assert_eq!(close.reason(), b"E_SERVER_CLOSING");
            }
            other => panic!("expected server shutdown, got {other:?}"),
        }
    })
    .await
    .expect("endpoint shutdown must finish");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn racing_local_close_and_peer_cleanup_leave_no_registry_owner() {
    let owner = unique_registry_owner();
    tokio::time::timeout(Duration::from_secs(5), async {
        let session = start_loopback_session(unique_registry_owner()).await;
        let id = register_for_close_test(&session, owner);
        let conn = crate::session_registry::for_tests().get(&id).unwrap().conn;
        session.conn.close_session(8, "peer done");
        conn.session_ended().await;

        // The peer has ended the session. Release the transport cleanup and a
        // simultaneous application close together, as on separate native threads.
        let start = Arc::new(tokio::sync::Barrier::new(2));
        let local = tokio::spawn({
            let id = id.clone();
            let start = Arc::clone(&start);
            async move {
                start.wait().await;
                crate::session_registry::for_tests().close_session(&id, 7, "done");
            }
        });
        start.wait().await;
        crate::session_registry::for_tests().remove(&id);
        local.await.unwrap();
        assert_eq!(
            crate::session_registry::for_tests().owner_entry_count(owner),
            0
        );
    })
    .await
    .expect("both close paths must finish");
}

#[tokio::test]
async fn forced_abort_releases_a_connection_flushing_a_local_close() {
    let owner = unique_registry_owner();
    tokio::time::timeout(Duration::from_secs(5), async {
        let session = start_loopback_session(unique_registry_owner()).await;
        let id = register_for_close_test(&session, owner);
        crate::session_registry::for_tests().close_session(&id, 7, "done");
        crate::session_registry::for_tests().abort_session(&id, 0, b"forced teardown");
        assert_eq!(
            crate::session_registry::for_tests().owner_entry_count(owner),
            0
        );
        session.conn.closed().await;
    })
    .await
    .expect("forced teardown must finish");
}

#[tokio::test]
async fn closing_during_accepted_dispatch_still_delivers_the_closed_event() {
    use crate::SessionEvent;
    use std::sync::Mutex;
    use std::task::{Context, Wake, Waker};
    use tokio::sync::{mpsc, oneshot};

    struct CloseOnAccepted {
        events: Mutex<mpsc::Receiver<SessionEvent>>,
        accepted: Mutex<Option<oneshot::Sender<String>>>,
    }

    impl Wake for CloseOnAccepted {
        fn wake(self: Arc<Self>) {
            let event = self.events.lock().unwrap().try_recv().unwrap();
            let SessionEvent::Accepted(session) = event else {
                panic!("expected Accepted first, got {event:?}");
            };
            // The producer has published Accepted and has not returned from send.
            crate::session_registry::for_tests().close_session(&session.id, 7, "done");
            self.accepted
                .lock()
                .unwrap()
                .take()
                .unwrap()
                .send(session.id)
                .unwrap();
        }
    }

    tokio::time::timeout(Duration::from_secs(5), async {
        let owner = unique_registry_owner();
        let (tx, rx) = mpsc::channel(8);
        let (accepted, id) = oneshot::channel();
        let observer = Arc::new(CloseOnAccepted {
            events: Mutex::new(rx),
            accepted: Mutex::new(Some(accepted)),
        });
        let waker = Waker::from(Arc::clone(&observer));
        assert!(
            observer
                .events
                .lock()
                .unwrap()
                .poll_recv(&mut Context::from_waker(&waker))
                .is_pending()
        );
        let (metrics, _shutdown, port) = start_loopback_server(owner, &Default::default(), tx);
        let cfg = crate::client::insecure_loopback_client_config().unwrap();
        let endpoint = wtransport::Endpoint::client(cfg).unwrap();
        let client = endpoint
            .connect(format!("https://127.0.0.1:{port}/"))
            .await
            .unwrap();
        let id = id.await.unwrap();
        match client.accept_bi().await.unwrap_err() {
            wtransport::error::ConnectionError::ApplicationClosed(close) => {
                assert_eq!(close.code().into_inner(), 7);
                assert_eq!(close.reason(), b"done");
            }
            other => panic!("expected application close, got {other:?}"),
        }
        let event = std::future::poll_fn(|cx| observer.events.lock().unwrap().poll_recv(cx)).await;
        assert!(matches!(event, Some(SessionEvent::Closed { id: closed, .. }) if closed == id));
        assert_eq!(
            crate::session_registry::for_tests().owner_entry_count(owner),
            0
        );
        assert_eq!(metrics.sessions_active.load(Ordering::SeqCst), 0);
    })
    .await
    .expect("an immediately closed session must deliver both events");
}

#[tokio::test]
async fn closed_datagram_delivery_waits_for_the_transport_before_releasing_ownership() {
    close_after_datagram_delivery_stops(false).await;
}

#[tokio::test]
async fn closed_datagram_delivery_reports_the_peers_close_code_and_reason() {
    close_after_datagram_delivery_stops(true).await;
}

async fn close_after_datagram_delivery_stops(peer_closes: bool) {
    use crate::SessionEvent;
    tokio::time::timeout(Duration::from_secs(5), async {
        let owner = unique_registry_owner();
        let (tx, mut events) = tokio::sync::mpsc::channel(8);
        let (metrics, shutdown, port) = start_loopback_server(owner, &Default::default(), tx);
        let cfg = crate::client::insecure_loopback_client_config().unwrap();
        let endpoint = wtransport::Endpoint::client(cfg).unwrap();
        let client = endpoint
            .connect(format!("https://127.0.0.1:{port}/"))
            .await
            .unwrap();
        let Some(SessionEvent::Accepted(session)) = events.recv().await else {
            panic!("expected Accepted")
        };

        // A local close drops the delivery receiver while its capsule is still
        // flushing. Stage those two events separately with a datagram in between.
        let session_registry::DatagramReadState { rx: datagrams, .. } =
            crate::session_registry::for_tests()
                .get_datagram_read_state(&session.id)
                .unwrap();
        datagrams.lock().await.close();
        client.send_datagram(b"one").unwrap();
        while metrics.datagrams_in.load(Ordering::Relaxed) == 0 {
            tokio::task::yield_now().await;
        }
        assert!(
            tokio::time::timeout(Duration::from_millis(100), events.recv())
                .await
                .is_err(),
            "closing datagram delivery released a live transport"
        );
        let started = Instant::now();
        if peer_closes {
            client.close_session(8, "peer finished");
        } else {
            crate::session_registry::for_tests().close_session(&session.id, 7, "done");
            drop(shutdown);
            match client.accept_bi().await.unwrap_err() {
                wtransport::error::ConnectionError::ApplicationClosed(close) => {
                    assert_eq!(close.code().into_inner(), 7);
                    assert_eq!(close.reason(), b"done");
                }
                other => panic!("expected the session close, got {other:?}"),
            }
        }
        let Some(SessionEvent::Closed { id, code, reason }) = events.recv().await else {
            panic!("expected Closed after Accepted");
        };
        assert_eq!(id, session.id);
        if peer_closes {
            assert_eq!(code, Some(8));
            assert_eq!(reason.as_deref(), Some("peer finished"));
        } else {
            assert!(
                started.elapsed() < Duration::from_millis(500),
                "server shutdown must stay prompt"
            );
        }
        assert_eq!(
            crate::session_registry::for_tests().owner_entry_count(owner),
            0
        );
    })
    .await
    .expect("datagram and close events must finish");
}

#[tokio::test]
async fn panic_watcher_isolates_live_sessions_by_scope() {
    use crate::panic_guard::PanicScope;
    use crate::spawn_tracked::{TaskKind, spawn_with_watcher};
    async fn panic_at(owner: u64, scope: PanicScope) {
        let metrics = Arc::new(crate::server_metrics::ServerMetrics::default());
        spawn_with_watcher(
            std::sync::Arc::clone(crate::engine::for_tests()),
            metrics,
            owner,
            TaskKind::Stream,
            scope,
            async {
                panic!("scope test");
            },
        )
        .await
        .expect("watcher must survive task panic");
    }
    async fn verify_close(session: &LoopbackSession) {
        match session.conn.closed().await {
            wtransport::error::ConnectionError::ApplicationClosed(close) => {
                assert_eq!(close.code().into_inner(), 0);
                assert_eq!(close.reason(), b"panic teardown");
            }
            other => panic!("expected panic close, got {other:?}"),
        }
    }
    tokio::time::timeout(Duration::from_secs(10), async {
        let owner = unique_registry_owner();
        let other_owner = unique_registry_owner();
        let target = start_loopback_session(unique_registry_owner()).await;
        let sibling = start_loopback_session(unique_registry_owner()).await;
        let second = start_loopback_session(unique_registry_owner()).await;
        let control = start_loopback_session(other_owner).await;
        let a = register_for_close_test(&target, owner);
        let b = register_for_close_test(&sibling, owner);
        let c = register_for_close_test(&second, owner);
        struct Cleanup([String; 3]);
        impl Drop for Cleanup {
            fn drop(&mut self) {
                for id in &self.0 {
                    crate::session_registry::for_tests().remove(id);
                }
            }
        }
        let _cleanup = Cleanup([a.clone(), b.clone(), c.clone()]);
        let reaps = || {
            [&target, &sibling, &second, &control]
                .map(|s| s.metrics.sessions_closed_by_reap.load(Ordering::Relaxed))
        };
        assert_eq!(reaps(), [0; 4]);
        panic_at(owner, PanicScope::LogOnly).await;
        assert_eq!(reaps(), [0; 4], "log-only must not reap");
        for id in [&a, &b, &c, &control.id] {
            assert!(
                crate::session_registry::for_tests().get(id).is_some(),
                "log-only affected {id}"
            );
        }
        panic_at(owner, PanicScope::session_for_tests(&a)).await;
        assert!(
            crate::session_registry::for_tests().get(&a).is_none(),
            "session panic must remove target"
        );
        for id in [&b, &c, &control.id] {
            assert!(
                crate::session_registry::for_tests().get(id).is_some(),
                "session panic affected {id}"
            );
        }
        verify_close(&target).await;
        assert_eq!(reaps(), [0; 4], "session panic must not count as shutdown");
        panic_at(owner, PanicScope::server_for_tests(owner)).await;
        for id in [&b, &c] {
            assert!(
                crate::session_registry::for_tests().get(id).is_none(),
                "server panic must remove each sibling"
            );
        }
        verify_close(&sibling).await;
        verify_close(&second).await;
        assert_eq!(
            reaps(),
            [0, 1, 1, 0],
            "server panic must reap each owned live session once"
        );
        assert_eq!(
            crate::session_registry::for_tests().owner_of(&control.id),
            Some(other_owner)
        );
        control
            .conn
            .send_datagram(vec![7])
            .expect("other owner stays live");
    })
    .await
    .expect("bounded live panic teardown");
}
