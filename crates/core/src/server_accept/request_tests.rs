//! A server that asks its application about every CONNECT, over a real
//! connection.

use super::{Refusal, SessionRequest};
use crate::SessionEvent;
use crate::server_metrics::ServerMetrics;
use crate::server_spawn::{ServerSpawn, ShutdownOnDrop, spawn_server_instance};
use std::sync::Arc;
use std::sync::atomic::Ordering::SeqCst;
use std::time::Duration;
use tokio::sync::mpsc;
use wtransport::endpoint::ConnectOptions;
use wtransport::error::{ConnectingError, ConnectionError};

async fn soon<T>(what: &str, future: impl Future<Output = T>) -> T {
    tokio::time::timeout(Duration::from_secs(10), future)
        .await
        .unwrap_or_else(|_| panic!("{what} took too long"))
}

struct Asking {
    requests: mpsc::Receiver<SessionRequest>,
    events: mpsc::Receiver<SessionEvent>,
    metrics: Arc<ServerMetrics>,
    shutdown: ShutdownOnDrop,
    port: u16,
}

fn server(limits: impl FnOnce(&mut crate::limits::Limits)) -> Asking {
    let (request_tx, requests) = mpsc::channel(8);
    let (session_tx, events) = mpsc::channel(8);
    let metrics = Arc::<ServerMetrics>::default();
    let resolver = crate::server_tls::build_default_dev_resolver().expect("dev resolver");
    let mut spawn = ServerSpawn {
        request_tx: Some(request_tx),
        session_tx: Some(session_tx),
        ..ServerSpawn::local(
            crate::engine::next_server_id(),
            Arc::clone(&metrics),
            resolver,
        )
    };
    limits(&mut spawn.limits);
    let (shutdown, port) = spawn_server_instance(spawn).expect("server starts");
    Asking {
        requests,
        events,
        metrics,
        shutdown: ShutdownOnDrop(Some(shutdown)),
        port,
    }
}

type Connected = Result<wtransport::Connection, ConnectingError>;

impl Asking {
    fn connect(&self, path: &str) -> tokio::task::JoinHandle<Connected> {
        let options = ConnectOptions::builder(format!("https://127.0.0.1:{}{path}", self.port))
            .add_header("origin", "https://app.example")
            .add_header("x-room", "blue")
            .build();
        tokio::spawn(async move {
            let config = crate::client::insecure_loopback_client_config().expect("config");
            let endpoint = wtransport::Endpoint::client(config).expect("endpoint");
            endpoint.connect(options).await
        })
    }

    async fn request(&mut self) -> SessionRequest {
        soon("a request", self.requests.recv())
            .await
            .expect("a request")
    }

    /// Every slot the request took is given back.
    async fn is_idle(&self) {
        soon("the slots", async {
            while self.metrics.handshakes_in_flight.load(SeqCst) != 0
                || self.metrics.sessions_active.load(SeqCst) != 0
            {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await;
    }
}

async fn failure(connect: tokio::task::JoinHandle<Connected>) -> ConnectingError {
    let connected = soon("the connect", connect).await.expect("no panic");
    connected.expect_err("the connect fails")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_request_says_what_was_asked_for_and_accepting_it_gives_the_session() {
    let mut server = server(|_| {});
    let connect = server.connect("/rooms/7?k=v");
    let request = server.request().await;
    let info = request.info();
    assert_eq!(info.authority, format!("127.0.0.1:{}", server.port));
    assert_eq!(info.path, "/rooms/7?k=v");
    assert_eq!(info.origin.as_deref(), Some("https://app.example"));
    let field = |name: &str| {
        let found = info.headers.iter().find(|(n, _)| n == name);
        found.map(|(_, value)| value.as_str())
    };
    assert_eq!(field("x-room"), Some("blue"));
    assert!(info.headers.iter().all(|(name, _)| !name.starts_with(':')));
    assert!(info.peer.ip().is_loopback() && info.peer.port() != 0);
    assert!(!info.early_data);
    assert!(!connect.is_finished(), "not answered before it is decided");
    assert_eq!(server.metrics.handshakes_in_flight.load(SeqCst), 1);

    let accepted = soon("the session", request.accept())
        .await
        .expect("accepted");
    let event = soon("the event", server.events.recv()).await;
    assert!(
        matches!(&event, Some(SessionEvent::Accepted(a)) if a.id == accepted.id),
        "{event:?}"
    );
    let session = soon("the connect", connect).await.expect("no panic");
    assert!(session.is_ok(), "{:?}", session.err());
    assert_eq!(server.metrics.handshakes_in_flight.load(SeqCst), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_rejected_or_dropped_request_never_becomes_a_session() {
    let mut server = server(|_| {});
    let refusals = [
        Some(Refusal::Forbidden),
        Some(Refusal::NotFound),
        Some(Refusal::TooManyRequests),
        None,
    ];
    for refusal in refusals {
        let connect = server.connect("/");
        let request = server.request().await;
        match refusal {
            Some(refusal) => request.reject(refusal),
            None => drop(request),
        }
        let error = failure(connect).await;
        assert!(
            matches!(error, ConnectingError::SessionRejected),
            "{refusal:?}: {error:?}"
        );
        server.is_idle().await;
    }
    assert!(
        server.events.try_recv().is_err(),
        "no session was announced"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_undecided_request_holds_its_slot_until_the_handshake_deadline() {
    let mut server = server(|limits| {
        limits.handshake_timeout_ms = 700;
        limits.max_handshakes_in_flight = 1;
    });
    let connect = server.connect("/");
    let request = server.request().await;
    let refused = failure(server.connect("/")).await;
    assert!(
        matches!(
            refused,
            ConnectingError::ConnectionError(ConnectionError::ConnectionClosed(_))
        ),
        "the only slot is taken: {refused:?}"
    );
    failure(connect).await;
    server.is_idle().await;
    let late = soon("a late accept", request.accept()).await.unwrap_err();
    assert_eq!(late.code, crate::error::WtCode::ESessionClosed);
    assert!(server.events.try_recv().is_err());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_closing_server_answers_the_requests_nobody_decided() {
    let mut server = server(|_| {});
    let connect = server.connect("/");
    let request = server.request().await;
    drop(server.shutdown);
    let error = failure(connect).await;
    assert!(
        matches!(&error, ConnectingError::ConnectionError(ConnectionError::ApplicationClosed(c))
            if c.code().into_inner() == 3993),
        "{error:?}"
    );
    assert!(soon("a late accept", request.accept()).await.is_err());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_limits_refuse_before_the_application_is_asked() {
    let mut server = server(|limits| limits.max_sessions = 1);
    let first = server.connect("/");
    let request = server.request().await;
    failure(server.connect("/")).await;
    assert!(
        server.requests.try_recv().is_err(),
        "it never saw the second"
    );
    drop(request.accept());
    let session = soon("the first", first).await.expect("no panic");
    assert!(session.is_ok(), "a dropped accept is still an accept");
}
