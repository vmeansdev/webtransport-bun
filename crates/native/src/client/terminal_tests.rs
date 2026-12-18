//! A client session or connect whose task panics must still settle: the close
//! is reported once, the connection goes, and nothing waits for ever.

use super::client_tests::loopback_client_connection;
use super::{
    CLIENT_HANDLE_REGISTRY, ClientSessionClosed, ClientSessionHandle, ConnectResult,
    connect_outcome, insert_registry_entry, remove_registry_entry,
};
use crate::panic_guard::{PANIC_POINTS, panic_owner};
use std::future::Future;
use std::sync::{Arc, OnceLock};
use std::time::Duration;
use tokio::sync::mpsc;

async fn bounded<T>(what: &str, wait: impl Future<Output = T>) -> T {
    let out = tokio::time::timeout(Duration::from_secs(3), wait).await;
    out.unwrap_or_else(|_| panic!("timed out: {what}"))
}

struct Session {
    handle: ClientSessionHandle,
    server: wtransport::Connection,
    closes: mpsc::UnboundedReceiver<ClientSessionClosed>,
    _server_endpoint: wtransport::Endpoint<wtransport::endpoint::endpoint_side::Server>,
}

async fn session(id: &str) -> Session {
    let (conn, endpoint, _port, accepted) = loopback_client_connection().await;
    let (_server_endpoint, server) = accepted.await.expect("accept task");
    let (report, closes) = mpsc::unbounded_channel();
    let connected = crate::client::ConnectedSession {
        id: id.into(),
        peer_ip: "127.0.0.1".into(),
        peer_port: 0,
        conn,
        endpoint: Some(Arc::new(endpoint)),
        release_guard: None,
        zero_rtt: None,
    };
    let handle = ClientSessionHandle::spawn_session_task(
        connected,
        move |closed| {
            let _ = report.send(closed);
        },
        2_000,
        crate::limits::Limits::default(),
        None,
    );
    Session {
        handle,
        server,
        closes,
        _server_endpoint,
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_client_session_that_panics_still_ends_once_and_completely() {
    for stage in [
        "before the close is reported",
        "after the close is reported",
    ] {
        let mut s = session("terminal-panic").await;
        let owner = panic_owner(&*s.handle.transport);
        PANIC_POINTS.lock().unwrap().push((owner, stage));
        let close = s.handle.close_tx.as_ref().expect("close signal");
        close.send((7, "done".into())).expect("session running");

        let closed = bounded(stage, s.closes.recv())
            .await
            .expect("JavaScript must hear the close");
        assert_eq!(
            (closed.id.as_str(), closed.code, closed.reason.as_deref()),
            ("terminal-panic", Some(7), Some("done")),
            "{stage}: the resolved close survives the panic"
        );
        bounded(
            "the connection is reported gone",
            s.handle.transport.gone.wait(),
        )
        .await;
        assert!(s.handle.transport.conn().is_none(), "{stage}: released");
        let open = s.handle.stream_open_bi_tx.as_ref().expect("open loop");
        bounded("the request loops end", open.closed()).await;
        bounded("the server sees the end", s.server.closed()).await;
        assert!(
            bounded("the callback is gone", s.closes.recv())
                .await
                .is_none(),
            "{stage}: one close report"
        );
        let mut points = PANIC_POINTS.lock().unwrap();
        assert!(!points.iter().any(|p| p.0 == owner), "{stage}: not reached");
        points.retain(|p| p.0 != owner);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_connect_that_panics_after_registering_takes_its_session_back() {
    let id = "connect-panic";
    let mut s = session(id).await;
    let registered = OnceLock::new();
    let handle = s.handle;
    let outcome = connect_outcome(&registered, async {
        registered.set(id.to_string()).unwrap();
        insert_registry_entry(&CLIENT_HANDLE_REGISTRY, handle);
        panic!("connect probe");
    })
    .await;
    let ConnectResult::Err(message) = outcome else {
        panic!("a panicked connect must not succeed");
    };
    assert_eq!(message, "E_INTERNAL: connect task panicked");
    let left = remove_registry_entry(&CLIENT_HANDLE_REGISTRY, id).value;
    assert!(left.is_none(), "nobody can ever take this session");
    bounded("the session is closed", s.server.closed()).await;
    assert!(bounded("its close", s.closes.recv()).await.is_some());
    // Its close leaves the process-wide list before this runtime goes.
    tokio::task::spawn_blocking(|| {
        super::wait_until_drained(
            super::prune_closing_connections,
            super::CLOSE_IN_FLIGHT_LIMIT,
        )
    })
    .await
    .expect("flush");

    let nothing = connect_outcome(&OnceLock::new(), async { panic!("early probe") }).await;
    assert!(matches!(nothing, ConnectResult::Err(_)));
}
