//! The messages JavaScript gets when a client stream open is refused,
//! recorded before the open replies carried `WtError` (proposal P4 4.2).

use super::client_tests::loopback_client_connection;
use super::{ClientSession, ClientSessionClosed};
use crate::error::WtCode;
use crate::session_registry::OpenAttempt;
use std::future::Future;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::mpsc;

pub(super) async fn bounded<T>(what: &str, wait: impl Future<Output = T>) -> T {
    let out = tokio::time::timeout(Duration::from_secs(3), wait).await;
    out.unwrap_or_else(|_| panic!("timed out: {what}"))
}

pub(super) struct OneOfEach {
    pub(super) client: ClientSession,
    closes: mpsc::UnboundedReceiver<ClientSessionClosed>,
    pub(super) server: wtransport::Connection,
    _server_endpoint: wtransport::Endpoint<wtransport::endpoint::endpoint_side::Server>,
}

/// A client session over loopback with room for one stream of each kind.
pub(super) async fn session_with_one_of_each() -> OneOfEach {
    let (conn, endpoint, _port, accepted) = loopback_client_connection().await;
    let (server_endpoint, server) = accepted.await.expect("accept task");
    let (report, closes) = mpsc::unbounded_channel::<ClientSessionClosed>();
    let limits = crate::limits::Limits {
        max_streams_per_session_bidi: 1,
        max_streams_per_session_uni: 1,
        ..crate::limits::Limits::default()
    };
    let client = ClientSession::spawn_session_task(
        crate::engine::for_tests(),
        crate::client::ConnectedSession {
            id: "open-replies".into(),
            peer_ip: "127.0.0.1".into(),
            peer_port: 0,
            conn,
            endpoint: Some(Arc::new(endpoint)),
            release_guard: None,
            zero_rtt: None,
        },
        move |closed| {
            let _ = report.send(closed);
        },
        2_000,
        limits,
        None,
    );
    OneOfEach {
        client,
        closes,
        server,
        _server_endpoint: server_endpoint,
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn refused_opens_keep_their_messages() {
    let mut session = session_with_one_of_each().await;
    let handle = &session.client;
    // The open owns its request queue, not the handle: the handle it came
    // from is gone before it is awaited.
    let opening = handle.clone().create_bidi_stream();
    let _bidi = bounded("first bidi", opening)
        .await
        .expect("first bidi is within the cap");
    let _uni = bounded("first uni", handle.create_uni_stream())
        .await
        .expect("first uni is within the cap");
    let refused_bidi = bounded("second bidi", handle.create_bidi_stream()).await;
    assert_eq!(
        refused_bidi.err().expect("over the bidi cap").to_string(),
        "E_LIMIT_EXCEEDED"
    );
    let refused_uni = bounded("second uni", handle.create_uni_stream()).await;
    assert_eq!(
        refused_uni.err().expect("over the uni cap").to_string(),
        "E_LIMIT_EXCEEDED"
    );

    session.server.close(0u32.into(), b"");
    bounded("session end", session.closes.recv())
        .await
        .expect("close reported");
    let after_end = bounded("open after end", handle.create_bidi_stream()).await;
    assert_eq!(
        after_end.err().expect("session ended").to_string(),
        "E_SESSION_CLOSED"
    );
    let accept_after_end = bounded("accept after end", handle.accept_uni_stream()).await;
    assert_eq!(
        accept_after_end.err().expect("session ended").to_string(),
        "E_SESSION_CLOSED"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_waiting_open_gets_the_slot_another_stream_frees() {
    let session = session_with_one_of_each().await;
    let client = &session.client;
    let held = bounded("first bidi", client.create_bidi_stream())
        .await
        .expect("within the cap");
    let waiting = tokio::spawn(client.open_bidi_stream_within(60_000, OpenAttempt::First));
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(!waiting.is_finished(), "the only slot is taken");
    held.dispose();
    drop(held);
    bounded("freed slot", waiting)
        .await
        .expect("no panic")
        .expect("the freed slot");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_waiting_open_times_out_or_ends_with_its_session() {
    let mut session = session_with_one_of_each().await;
    let _held = bounded("first uni", session.client.create_uni_stream())
        .await
        .expect("within the cap");
    let timed_out = session
        .client
        .open_uni_stream_within(20, OpenAttempt::First);
    assert_eq!(
        bounded("timeout", timed_out)
            .await
            .err()
            .expect("no slot")
            .to_string(),
        "E_BACKPRESSURE_TIMEOUT: waitUntilAvailable timed out after 20ms"
    );
    let waiting = tokio::spawn(
        session
            .client
            .open_uni_stream_within(60_000, OpenAttempt::First),
    );
    tokio::time::sleep(Duration::from_millis(50)).await;
    session.server.close(0u32.into(), b"");
    let ended = bounded("session end", waiting).await.expect("no panic");
    // With the peer's reason or without: the end reaches both the request
    // and the wait.
    assert_eq!(
        ended.err().expect("session ended").code,
        WtCode::ESessionClosed
    );
    bounded("close report", session.closes.recv())
        .await
        .expect("close reported");
}

#[tokio::test]
async fn reported_close_rejects_even_with_a_live_unserviced_queue() {
    let (sender, mut receiver) = mpsc::channel::<tokio::sync::oneshot::Sender<()>>(1);
    let closed = std::sync::atomic::AtomicBool::new(true);
    let reply = super::session::request(&sender, &closed);
    let error = bounded("closed queue admission", reply).await.unwrap_err();
    assert_eq!(error.to_string(), "E_SESSION_CLOSED");
    assert!(matches!(
        receiver.try_recv(),
        Err(mpsc::error::TryRecvError::Empty)
    ));
}
