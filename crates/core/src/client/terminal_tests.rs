//! A client session or connect whose task panics must still settle: the close
//! is reported once, the connection goes, and nothing waits for ever.

use super::client_tests::loopback_client_connection;
use super::{ClientSession, ClientSessionClosed};
use crate::panic_guard::{PANIC_POINTS, panic_owner};
use std::future::Future;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::mpsc;

async fn bounded<T>(what: &str, wait: impl Future<Output = T>) -> T {
    let out = tokio::time::timeout(Duration::from_secs(3), wait).await;
    out.unwrap_or_else(|_| panic!("timed out: {what}"))
}

struct Session {
    handle: ClientSession,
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
    let handle = ClientSession::spawn_session_task(
        crate::engine::for_tests(),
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
        let close = &s.handle.close_tx;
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
            s.handle
                .client_metrics
                .stream_budget
                .lifecycle
                .connection_gone(),
        )
        .await;
        assert!(s.handle.transport.conn().is_none(), "{stage}: released");
        let open = &s.handle.stream_open_bi_tx;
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
