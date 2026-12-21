//! A pooled session's close is witnessed by its own session, never by the
//! other sessions its endpoint carries.

use super::{CLOSE_IN_FLIGHT_LIMIT, ClientEndpoint, closing_entry};
use std::sync::Arc;
use std::time::Duration;
use wtransport::{ClientConfig, Endpoint, Identity, ServerConfig};

/// One client endpoint, as a pool holds it, with two sessions to one server.
async fn two_sessions_on_one_endpoint() -> (
    Arc<ClientEndpoint>,
    wtransport::Connection,
    wtransport::Connection,
    tokio::task::JoinHandle<(
        wtransport::Endpoint<wtransport::endpoint::endpoint_side::Server>,
        Vec<wtransport::Connection>,
    )>,
) {
    let identity = Identity::self_signed(["localhost", "127.0.0.1"]).expect("identity");
    let server = Endpoint::server(
        ServerConfig::builder()
            .with_bind_address(([127, 0, 0, 1], 0).into())
            .with_identity(identity)
            .build(),
    )
    .expect("server endpoint");
    let url = format!(
        "https://127.0.0.1:{}",
        server.local_addr().expect("server addr").port()
    );
    let accepted = tokio::spawn(async move {
        let mut sessions = Vec::new();
        for _ in 0..2 {
            let request = server.accept().await.await.expect("incoming");
            sessions.push(request.accept().await.expect("session"));
        }
        (server, sessions)
    });
    let client = Arc::new(
        Endpoint::client(
            ClientConfig::builder()
                .with_bind_address(([127, 0, 0, 1], 0).into())
                .with_no_cert_validation()
                .build(),
        )
        .expect("client endpoint"),
    );
    let connect = |client: Arc<ClientEndpoint>, url: String| async move {
        tokio::time::timeout(Duration::from_secs(10), client.connect(url))
            .await
            .expect("connect in time")
            .expect("connect")
    };
    let first = connect(Arc::clone(&client), url.clone()).await;
    let second = connect(Arc::clone(&client), url).await;
    (client, first, second, accepted)
}

async fn settles(entry: &super::ClosingConnection, within: Duration) -> bool {
    let until = tokio::time::Instant::now() + within;
    while tokio::time::Instant::now() < until {
        if entry.close_sent() {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    entry.close_sent()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_pooled_close_does_not_wait_on_an_unrelated_session() {
    let (client, closing, unrelated, accepted) = two_sessions_on_one_endpoint().await;
    let _server = tokio::time::timeout(Duration::from_secs(10), accepted)
        .await
        .expect("both sessions accepted in time")
        .expect("accept task");
    let (entry, watch) = closing_entry(&closing, None, std::time::Instant::now());
    let watch = tokio::spawn(watch);

    // Not closed yet: nothing has told the peer, so the entry is pending.
    assert!(
        !settles(&entry, Duration::from_millis(200)).await,
        "a pooled entry settled before its session was closed"
    );

    closing.close_session(0, "");
    let started = std::time::Instant::now();
    assert!(
        settles(&entry, CLOSE_IN_FLIGHT_LIMIT / 2).await,
        "a pooled close waited on the other session its endpoint carries"
    );
    assert!(
        started.elapsed() < CLOSE_IN_FLIGHT_LIMIT / 2,
        "the pooled close took {:?}",
        started.elapsed()
    );
    assert!(
        unrelated.quic_connection().close_reason().is_none(),
        "the unrelated session must still be open"
    );
    // The endpoint still counts the other session, so its count could never
    // have said this close was out.
    assert!(client.open_connections() >= 1);
    tokio::time::timeout(Duration::from_secs(1), watch)
        .await
        .expect("the watch ends once the close is out")
        .expect("watch task");
}
