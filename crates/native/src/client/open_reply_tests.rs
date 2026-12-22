//! The messages JavaScript gets when a client stream open is refused,
//! recorded before the open replies carried `WtError` (proposal P4 4.2).

use super::client_tests::loopback_client_connection;
use super::{ClientSessionClosed, ClientSessionHandle};
use std::future::Future;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::mpsc;

async fn bounded<T>(what: &str, wait: impl Future<Output = T>) -> T {
    let out = tokio::time::timeout(Duration::from_secs(3), wait).await;
    out.unwrap_or_else(|_| panic!("timed out: {what}"))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn refused_opens_keep_their_messages() {
    let (conn, endpoint, _port, accepted) = loopback_client_connection().await;
    let (_server_endpoint, server) = accepted.await.expect("accept task");
    let (report, mut closes) = mpsc::unbounded_channel::<ClientSessionClosed>();
    let limits = crate::limits::Limits {
        max_streams_per_session_bidi: 1,
        max_streams_per_session_uni: 1,
        ..crate::limits::Limits::default()
    };
    let handle = ClientSessionHandle::spawn_session_task(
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
    // The open owns its request queue, not the handle: the handle it came
    // from is gone before it is awaited.
    let opening = handle.clone().create_bidi_stream_inner();
    let _bidi = bounded("first bidi", opening)
        .await
        .expect("first bidi is within the cap");
    let _uni = bounded("first uni", handle.create_uni_stream_inner())
        .await
        .expect("first uni is within the cap");
    let refused_bidi = bounded("second bidi", handle.create_bidi_stream_inner()).await;
    assert_eq!(
        refused_bidi.err().expect("over the bidi cap").to_string(),
        "E_LIMIT_EXCEEDED"
    );
    let refused_uni = bounded("second uni", handle.create_uni_stream_inner()).await;
    assert_eq!(
        refused_uni.err().expect("over the uni cap").to_string(),
        "E_LIMIT_EXCEEDED"
    );

    server.close(0u32.into(), b"");
    bounded("session end", closes.recv())
        .await
        .expect("close reported");
    let after_end = bounded("open after end", handle.create_bidi_stream_inner()).await;
    assert_eq!(
        after_end.err().expect("session ended").to_string(),
        "E_SESSION_CLOSED"
    );
    let accept_after_end = bounded("accept after end", handle.accept_uni_stream_inner()).await;
    assert_eq!(
        accept_after_end.err().expect("session ended").to_string(),
        "E_SESSION_CLOSED"
    );
}

#[tokio::test]
async fn reported_close_rejects_even_with_a_live_unserviced_queue() {
    let (sender, mut receiver) = mpsc::channel::<tokio::sync::oneshot::Sender<()>>(1);
    let closed = std::sync::atomic::AtomicBool::new(true);
    let reply = super::session_ops::request(&sender, &closed);
    let error = bounded("closed queue admission", reply).await.unwrap_err();
    assert_eq!(error.to_string(), "E_SESSION_CLOSED");
    assert!(matches!(
        receiver.try_recv(),
        Err(mpsc::error::TryRecvError::Empty)
    ));
}
