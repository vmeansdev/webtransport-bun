//! A connect its caller gave up on leaves no session and no socket behind.

use super::{ClientConfig, ClientSession, ClientTimeouts, ClientTrust};
use crate::limits::Limits;
use crate::server_spawn::{ServerSpawn, spawn_server_instance};
use crate::{SERVER_CLOSING_CLOSE_CODE, SessionEvent};
use std::time::Duration;
use tokio::sync::{mpsc, watch};

async fn soon<T>(what: &str, future: impl Future<Output = T>) -> T {
    tokio::time::timeout(Duration::from_secs(10), future)
        .await
        .unwrap_or_else(|_| panic!("{what} took too long"))
}

fn config(handshake_ms: u64) -> ClientConfig {
    ClientConfig {
        trust: ClientTrust::Insecure,
        timeouts: ClientTimeouts::new(Some(handshake_ms), None, None),
        ..ClientConfig::default()
    }
}

async fn connect(url: String, handshake_ms: u64, closed: mpsc::UnboundedSender<()>) -> String {
    let connected = open(url, handshake_ms, closed).await;
    connected.err().expect("the connect fails").to_string()
}

async fn open(
    url: String,
    handshake_ms: u64,
    closed: mpsc::UnboundedSender<()>,
) -> crate::error::WtResult<ClientSession> {
    ClientSession::connect(
        crate::engine::for_tests(),
        &url,
        Ok(&config(handshake_ms)),
        Limits::default(),
        None,
        move |_| {
            let _ = closed.send(());
        },
    )
    .await
}

struct Peer {
    events: mpsc::Receiver<SessionEvent>,
    shutdown: watch::Sender<()>,
    url: String,
    id: u64,
}

fn peer() -> Peer {
    let id = crate::engine::next_server_id();
    let (session_tx, events) = mpsc::channel(8);
    let resolver = crate::server_tls::build_default_dev_resolver().expect("dev resolver");
    let (shutdown, port) = spawn_server_instance(ServerSpawn {
        session_tx: Some(session_tx),
        ..ServerSpawn::local(id, Default::default(), resolver)
    })
    .expect("server starts");
    Peer {
        events,
        shutdown,
        url: format!("https://127.0.0.1:{port}/"),
        id,
    }
}

impl Peer {
    async fn accepted(&mut self) {
        let event = soon("an accept", self.events.recv()).await;
        assert!(
            matches!(event, Some(SessionEvent::Accepted(_))),
            "{event:?}"
        );
    }

    async fn closed(&mut self) -> (Option<u32>, Option<String>) {
        match soon("a close", self.events.recv()).await {
            Some(SessionEvent::Closed { code, reason, .. }) => (code, reason),
            other => panic!("expected a close, got {other:?}"),
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_session_whose_connect_nobody_waited_for_closes() {
    let mut peer = peer();
    let (closed, mut closes) = mpsc::unbounded_channel();
    let connect = tokio::spawn(open(peer.url.clone(), 10_000, closed));
    peer.accepted().await;
    soon("the connect", async {
        while !connect.is_finished() {
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
    })
    .await;
    assert!(closes.try_recv().is_err(), "open until its caller is gone");
    drop(connect);
    assert_eq!(
        peer.closed().await.0,
        Some(0),
        "the peer sees a plain close"
    );
    soon("the client's own close", closes.recv()).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_connect_given_up_mid_handshake_stops_sending() {
    let silent = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let url = format!("https://{}/", silent.local_addr().unwrap());
    let (closed, mut closes) = mpsc::unbounded_channel();
    let mut packet = [0u8; 2048];
    tokio::select! {
        gave_up = connect(url, 10_000, closed) => panic!("settled: {gave_up}"),
        hello = soon("the first packet", silent.recv(&mut packet)) => {
            hello.expect("a ClientHello");
        }
    }
    // Whatever was on its way when the connect was dropped.
    let quiet = Duration::from_millis(200);
    while tokio::time::timeout(quiet, silent.recv(&mut packet))
        .await
        .is_ok()
    {}
    // An initial is sent again after one second.
    let again = tokio::time::timeout(Duration::from_millis(1500), silent.recv(&mut packet));
    assert!(again.await.is_err(), "the dropped connect still sends");
    let never = closes.recv().await;
    assert_eq!(never, None, "no session, so no close to report");
}

/// One deadline covers the whole connect, and says how long it was.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_silent_peer_ends_the_connect_at_its_deadline() {
    let silent = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
    let url = format!("https://{}/", silent.local_addr().unwrap());
    let failure = connect(url, 100, mpsc::unbounded_channel().0);
    assert_eq!(
        soon("the deadline", failure).await,
        "E_HANDSHAKE_TIMEOUT: connect timed out after 100ms"
    );
}

/// A session the server's close swept carries the close pair its peer was
/// sent, though a connection closed locally reports none.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_session_ended_by_the_servers_close_reports_the_closing_pair() {
    let mut peer = peer();
    let session = soon(
        "connect",
        open(peer.url.clone(), 10_000, mpsc::unbounded_channel().0),
    )
    .await
    .expect("connect");
    peer.accepted().await;
    let _ = peer.shutdown.send(());
    crate::session_registry::for_tests().close_all_for_owner(
        peer.id,
        SERVER_CLOSING_CLOSE_CODE,
        crate::SERVER_CLOSING_CLOSE_REASON.as_bytes(),
    );
    assert_eq!(
        peer.closed().await,
        (Some(3993), Some("E_SERVER_CLOSING".to_string()))
    );
    drop(session);
}
