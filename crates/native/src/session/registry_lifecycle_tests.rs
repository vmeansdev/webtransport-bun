//! Ordered shutdown and cleanup of a real session registry entry.

use super::*;

// Give the test sole control of registry cleanup for this real connection.
// The native server's transport watcher still cleans up its own session ID.
fn register_for_close_test(session: &LoopbackSession, owner: u64) -> String {
    let id = format!("registry-{owner}-{}", session.id);
    let conn = session_registry::get(&session.id).expect("live session").0;
    session_registry::insert(
        id.clone(),
        owner,
        conn,
        Arc::clone(&session.metrics),
        crate::limits::Limits::default(),
        false,
    );
    id
}

#[tokio::test]
async fn locally_closed_registry_entry_is_owned_until_transport_cleanup() {
    let owner = unique_registry_owner();
    tokio::time::timeout(Duration::from_secs(5), async {
        let session = start_loopback_session(unique_registry_owner()).await;
        let id = register_for_close_test(&session, owner);
        session_registry::close_session(&id, 7, "done");
        assert!(session_registry::get(&id).is_none());
        assert_eq!(session_registry::owner_entry_count(owner), 1);
        session_registry::close_all_for_owner(owner, 3993, b"shutdown");
        session_registry::wait_for_owner_closes(owner).await;
        match session.conn.accept_bi().await.unwrap_err() {
            wtransport::error::ConnectionError::ApplicationClosed(close) => {
                assert_eq!(close.code().into_inner(), 7);
                assert_eq!(close.reason(), b"done");
            }
            other => panic!("expected application close, got {other:?}"),
        }
        session_registry::remove(&id);
        session_registry::close_session(&id, 9, "later");
        assert_eq!(session_registry::owner_entry_count(owner), 0);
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
        session_registry::wait_for_owner_closes(owner).await;
        assert!(session_registry::get(&id).is_none());
        session_registry::close_session(&id, 7, "too late");
        assert_eq!(session_registry::owner_entry_count(owner), 0);
        match session.conn.closed().await {
            wtransport::error::ConnectionError::ApplicationClosed(close) => {
                assert_eq!(
                    close.code().into_inner(),
                    crate::SERVER_CLOSING_CLOSE_CODE as u64
                );
                assert_eq!(
                    close.reason(),
                    crate::SERVER_CLOSING_CLOSE_REASON.as_bytes()
                );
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
        let conn = session_registry::get(&id).unwrap().0;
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
                session_registry::close_session(&id, 7, "done");
            }
        });
        start.wait().await;
        session_registry::remove(&id);
        local.await.unwrap();
        assert_eq!(session_registry::owner_entry_count(owner), 0);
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
        session_registry::close_session(&id, 7, "done");
        session_registry::abort_session(&id, 0, b"forced teardown");
        assert_eq!(session_registry::owner_entry_count(owner), 0);
        session.conn.closed().await;
    })
    .await
    .expect("forced teardown must finish");
}
