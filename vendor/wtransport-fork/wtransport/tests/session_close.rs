//! End-to-end coverage for closing a session at the WebTransport layer.

#![cfg(all(feature = "dangerous-configuration", feature = "self-signed"))]

mod session_server;

use anyhow::Result;
use session_server::connected;
use std::time::Duration;
use wtransport::error::ConnectionError;
use wtransport::Connection;

/// The peer reports the end of a session through whatever session operation it is in;
/// `closed` only ever reports the fate of the QUIC connection underneath.
async fn peer_close(connection: &Connection) -> ConnectionError {
    tokio::time::timeout(Duration::from_secs(5), connection.accept_bi())
        .await
        .expect("the close must reach the peer")
        .expect_err("the session has ended")
}

/// Closing at the session layer has to reach the peer as an application close carrying
/// the code and reason, not as a bare connection teardown.
///
/// This is also the ordering test: the close capsule travels on the CONNECT stream while
/// the connection close is a QUIC frame that overtakes buffered stream data. If the
/// connection were closed first, the peer would see either a plain connection close or —
/// if only the FIN survived — an application close with code 0 and no reason.
#[tokio::test]
async fn server_close_reaches_the_client_with_code_and_reason() -> Result<()> {
    let (_server, client, session) = connected().await?;

    session.close_session(42, "shutting down");

    match peer_close(&client).await {
        ConnectionError::ApplicationClosed(close) => {
            assert_eq!(close.code().into_inner(), 42);
            assert_eq!(close.reason(), b"shutting down");
        }
        other => panic!("expected an application close, got {other:?}"),
    }

    Ok(())
}

/// The same in the other direction: a client can end the session too.
#[tokio::test]
async fn client_close_reaches_the_server_with_code_and_reason() -> Result<()> {
    let (_server, client, session) = connected().await?;

    client.close_session(7, "done");

    match peer_close(&session).await {
        ConnectionError::ApplicationClosed(close) => {
            assert_eq!(close.code().into_inner(), 7);
            assert_eq!(close.reason(), b"done");
        }
        other => panic!("expected an application close, got {other:?}"),
    }

    Ok(())
}

/// A reason the wire format cannot carry is truncated rather than dropped or rejected.
#[tokio::test]
async fn an_over_long_reason_is_truncated() -> Result<()> {
    let (_server, client, session) = connected().await?;

    session.close_session(1, &"x".repeat(2000));

    match peer_close(&client).await {
        ConnectionError::ApplicationClosed(close) => {
            assert_eq!(close.reason().len(), 1024);
        }
        other => panic!("expected an application close, got {other:?}"),
    }

    Ok(())
}

/// The local side must not be left waiting on the peer: closing resolves the local
/// connection promptly whether or not the peer ever answers.
#[tokio::test]
async fn the_local_side_closes_promptly() -> Result<()> {
    let (_server, client, session) = connected().await?;

    session.close_session(3, "bye");

    let closed = tokio::time::timeout(Duration::from_secs(5), session.closed())
        .await
        .expect("the local close must not wait on the peer");

    assert!(matches!(closed, ConnectionError::LocallyClosed));

    drop(client);

    Ok(())
}

/// Streams the peer opened but the application never accepted are torn down with
/// `WEBTRANSPORT_SESSION_GONE`, rather than being left for the connection teardown.
#[tokio::test]
async fn unaccepted_streams_are_reset_with_session_gone() -> Result<()> {
    const SESSION_GONE: u64 = 0x170d_7b68;

    let (_server, client, session) = connected().await?;

    let mut stream = client.open_uni().await?.await?;
    stream.write_all(b"never read").await?;

    // Give the server's driver time to take the stream off the wire and queue it.
    tokio::time::sleep(Duration::from_millis(200)).await;

    session.close_session(0, "");

    let stopped = tokio::time::timeout(Duration::from_secs(5), stream.stopped())
        .await
        .expect("the stream must be stopped by the close");

    // A stop code at all tells us the session tore the stream down itself; had it been
    // left to the connection teardown, this would be `NotConnected`.
    match stopped {
        wtransport::error::StreamWriteError::Stopped(code) => {
            assert_eq!(code.into_inner(), SESSION_GONE);
        }
        other => panic!("expected the stream to be stopped, got {other:?}"),
    }

    Ok(())
}

/// A peer can close QUIC immediately after delivering the session capsule. Park the
/// receiving WebTransport driver until QUIC has received both, then ask for the reason.
#[cfg(feature = "quinn")]
#[test]
fn a_connection_close_right_behind_the_capsule_does_not_hide_its_code() -> Result<()> {
    use std::future::Future;
    use std::sync::Arc;
    use tokio::runtime::{Builder, Runtime};
    use wtransport::endpoint::IncomingSessionFuture;
    use wtransport::{Identity, ServerConfig};

    fn bounded<F: Future>(runtime: &Runtime, future: F) -> F::Output {
        runtime.block_on(async {
            tokio::time::timeout(Duration::from_secs(5), future)
                .await
                .expect("loopback operation exceeded five seconds")
        })
    }

    const H3_NO_ERROR: u32 = 0x100;
    let transport = Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()?;
    let receiver = Builder::new_current_thread().enable_all().build()?;
    let (server, clients) = {
        let _entered = transport.enter();
        let config = ServerConfig::builder()
            .with_bind_default(0)
            .with_identity(Identity::self_signed(["localhost"])?)
            .build();
        let server = quinn::Endpoint::server(config.quic_config().clone(), "127.0.0.1:0".parse()?)?;
        (server, Arc::new(session_server::client_endpoint()?))
    };
    let url = format!("https://{}", server.local_addr()?);

    for round in 0..40 {
        let client = transport.spawn({
            let endpoint = Arc::clone(&clients);
            let url = url.clone();
            async move { endpoint.connect(url).await }
        });
        // Accept QUIC on the transport runtime so it can acknowledge bytes while
        // the receiving WebTransport driver is parked on its own runtime.
        let connecting = bounded(&transport, async {
            server.accept().await.unwrap().accept()
        })?;
        let session = bounded(&receiver, async {
            IncomingSessionFuture::with_quic_connecting(connecting)
                .await?
                .accept()
                .await
        })?;
        let client = bounded(&transport, client)??;

        let raw_close = bounded(&transport, async {
            // Complete the CONNECT-stream flush before its three-second fallback.
            tokio::time::timeout(Duration::from_secs(2), async {
                client.close_session(7, "done");
                client.session_ended().await;
            })
            .await
            .expect("the receiving QUIC stack must acknowledge the capsule");
            client.quic_connection().close(H3_NO_ERROR.into(), b"");
            session.quic_connection().closed().await
        });
        assert!(
            matches!(&raw_close, quinn::ConnectionError::ApplicationClosed(close)
                if close.error_code == H3_NO_ERROR.into() && close.reason.is_empty()),
            "round {round}: expected an empty H3_NO_ERROR from QUIC, got {raw_close:?}"
        );

        match receiver.block_on(peer_close(&session)) {
            ConnectionError::ApplicationClosed(close) => {
                assert_eq!(close.code().into_inner(), 7, "round {round}");
                assert_eq!(close.reason(), b"done", "round {round}");
            }
            other => panic!("round {round}: expected the session close, got {other:?}"),
        }
    }

    Ok(())
}

/// `session_ended` waits for the close to be out, not for the connection: it stays
/// pending while the session is live and resolves once a local close is flushed.
#[tokio::test]
async fn session_ended_follows_the_close_not_the_connection() -> Result<()> {
    let (_server, client, session) = connected().await?;

    assert!(
        tokio::time::timeout(Duration::from_millis(100), session.session_ended())
            .await
            .is_err(),
        "a live session has not ended"
    );

    session.close_session(9, "bye");
    tokio::time::timeout(Duration::from_secs(2), session.session_ended())
        .await
        .expect("a flushed close ends the session");

    match peer_close(&client).await {
        ConnectionError::ApplicationClosed(close) => {
            assert_eq!(close.code().into_inner(), 9);
        }
        other => panic!("expected an application close, got {other:?}"),
    }

    Ok(())
}
