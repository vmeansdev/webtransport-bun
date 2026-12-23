//! End-to-end coverage for winding a session down without ending it.

#![cfg(all(feature = "dangerous-configuration", feature = "self-signed"))]

mod session_server;

use anyhow::Result;
use session_server::SessionServer;
use std::future::Future;
use std::task::{Context, Waker};
use std::time::Duration;
use wtransport::Connection;

async fn echo_once(client: &Connection, peer: &Connection, message: &[u8]) -> Result<Vec<u8>> {
    tokio::time::timeout(Duration::from_secs(5), async {
        let (mut send, mut recv) = client.open_bi().await?.await?;
        send.write_all(message).await?;
        send.finish().await?;

        let (mut peer_send, mut peer_recv) = peer.accept_bi().await?;
        let mut buffer = vec![0; message.len()];
        peer_recv.read_exact(&mut buffer).await?;
        assert_eq!(buffer, message, "request bytes after advisory");
        assert_eq!(
            peer_recv.read(&mut [0]).await?,
            None,
            "request FIN after advisory"
        );
        peer_send.write_all(&buffer).await?;
        peer_send.finish().await?;

        let mut echoed = vec![0; message.len()];
        recv.read_exact(&mut echoed).await?;
        assert_eq!(
            recv.read(&mut [0]).await?,
            None,
            "response FIN after advisory"
        );
        Ok(echoed)
    })
    .await?
}

async fn connected_with<F>(on_accept: F) -> Result<(SessionServer, Connection, Connection)>
where
    F: Fn(&Connection) + Send + Sync + 'static,
{
    tokio::time::timeout(
        Duration::from_secs(5),
        session_server::connected_with(on_accept),
    )
    .await?
}

async fn connected() -> Result<(SessionServer, Connection, Connection)> {
    connected_with(|_| {}).await
}

/// Draining is a warning, not an ending: the peer learns the session is winding down
/// while everything about it keeps working.
#[tokio::test]
async fn draining_notifies_the_peer_without_closing_the_session() -> Result<()> {
    let (_server, client, session) = connected().await?;

    session.drain_session();

    tokio::time::timeout(Duration::from_secs(5), client.draining())
        .await
        .expect("the drain must reach the peer");
    assert_eq!(
        client.peer_goaway_id(),
        None,
        "a session drain is not GOAWAY"
    );

    assert_eq!(
        echo_once(&client, &session, b"still here").await?,
        b"still here"
    );

    Ok(())
}

/// `GOAWAY` reaches the peer as the same warning, over the control stream rather than
/// the session's own.
#[tokio::test]
async fn goaway_notifies_the_peer_without_closing_the_session() -> Result<()> {
    let (_server, client, session) = connected().await?;

    session.send_goaway();

    tokio::time::timeout(Duration::from_secs(5), client.draining())
        .await
        .expect("the GOAWAY must reach the peer");
    assert_eq!(
        client.peer_goaway_id().map(|id| id.into_inner()),
        Some(session.session_id().into_varint().into_inner() + 4),
        "GOAWAY must identify the next request"
    );

    assert_eq!(
        echo_once(&client, &session, b"still here").await?,
        b"still here"
    );

    Ok(())
}

/// The identifier has to name the request after this session, whenever the `GOAWAY` is
/// asked for. Sending one the instant the session arrives is the case that catches the
/// CONNECT stream still in flight to the worker, where an identifier of zero would tell
/// the client the session it is running was never processed.
///
/// The race is decided by which side of a `select!` wins, so one round proves little;
/// the loop is what makes an unlucky ordering show up.
#[tokio::test]
async fn a_prompt_goaway_still_names_the_request_after_this_session() -> Result<()> {
    for _ in 0..16 {
        let (_server, client, session) = connected_with(|session| session.send_goaway()).await?;

        tokio::time::timeout(Duration::from_secs(5), client.draining())
            .await
            .expect("the GOAWAY must reach the peer");

        let expected = session.session_id().into_varint().into_inner() + 4;

        assert_eq!(
            client.peer_goaway_id().map(|id| id.into_inner()),
            Some(expected),
            "the GOAWAY must refuse only requests after this session"
        );
    }

    Ok(())
}

#[tokio::test]
async fn prompt_drains_leave_room_for_the_session_goaway() -> Result<()> {
    let (_server, client, session) = connected_with(|session| {
        for _ in 0..4 {
            session.drain_session();
        }
        session.send_goaway();
    })
    .await?;

    // Either advisory can wake draining(). Wait for the GOAWAY itself.
    let id = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if let Some(id) = client.peer_goaway_id() {
                break id;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await?;
    assert_eq!(
        id.into_inner(),
        session.session_id().into_varint().into_inner() + 4
    );
    Ok(())
}

/// Asking twice changes nothing. A second `GOAWAY` may only lower the identifier, so
/// repeating one this endpoint has already sent is not something to put on the wire: a
/// client that saw a higher identifier arrive would be right to end the connection.
#[tokio::test]
async fn goaway_asked_for_twice_is_sent_once() -> Result<()> {
    for _ in 0..16 {
        let (_server, client, session) = connected_with(|session| {
            session.send_goaway();
            session.send_goaway();
        })
        .await?;

        tokio::time::timeout(Duration::from_secs(5), client.draining())
            .await
            .expect("the GOAWAY must reach the peer");

        let expected = session.session_id().into_varint().into_inner() + 4;

        // Long enough for a second GOAWAY to have arrived and, being higher than the
        // first, to have taken the connection down with it.
        tokio::time::sleep(Duration::from_millis(100)).await;

        assert_eq!(
            client.peer_goaway_id().map(|id| id.into_inner()),
            Some(expected)
        );

        assert_eq!(
            echo_once(&client, &session, b"still here").await?,
            b"still here"
        );
    }

    Ok(())
}

/// Waiting on a session that is already draining resolves at once rather than waiting
/// for a second notification that will never come.
#[tokio::test]
async fn draining_resolves_immediately_once_notified() -> Result<()> {
    let (_server, client, session) = connected().await?;

    session.drain_session();

    tokio::time::timeout(Duration::from_secs(5), client.draining())
        .await
        .expect("the drain must reach the peer");

    assert!(
        Box::pin(client.draining())
            .as_mut()
            .poll(&mut Context::from_waker(Waker::noop()))
            .is_ready(),
        "a sticky drain must be ready on the first poll"
    );
    tokio::time::timeout(Duration::from_millis(100), client.draining())
        .await
        .expect("a session already draining must not wait again");

    Ok(())
}
