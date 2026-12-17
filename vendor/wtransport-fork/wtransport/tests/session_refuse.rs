//! Refusing a session request by closing the connection, without answering it.

#![cfg(all(feature = "dangerous-configuration", feature = "self-signed"))]

mod session_server;

use anyhow::Result;
use session_server::client_endpoint;
use std::time::Duration;
use wtransport::error::ConnectingError;
use wtransport::error::ConnectionError;
use wtransport::Endpoint;
use wtransport::Identity;
use wtransport::ServerConfig;
use wtransport::VarInt;

/// The client's connect fails with the server's code and reason: it never sees a
/// `200`, so there is no moment at which its session counts as established.
#[tokio::test]
async fn a_closed_request_fails_the_clients_connect_with_its_code() -> Result<()> {
    let config = ServerConfig::builder()
        .with_bind_default(0)
        .with_identity(Identity::self_signed(["localhost", "127.0.0.1", "::1"])?)
        .build();
    let server = Endpoint::server(config)?;
    let port = server.local_addr()?.port();
    let refuse = async {
        let request = server.accept().await.await.expect("incoming");
        request.close(VarInt::from_u32(3992), b"E_LIMIT_EXCEEDED");
    };

    let client = client_endpoint()?;
    let connect = client.connect(format!("https://localhost:{port}"));
    let (result, ()) = tokio::time::timeout(Duration::from_secs(5), async {
        tokio::join!(connect, refuse)
    })
    .await
    .expect("both refusal and client connect must finish within five seconds");

    match result {
        Err(ConnectingError::ConnectionError(ConnectionError::ApplicationClosed(close))) => {
            assert_eq!(close.code().into_inner(), 3992, "refusal code");
            assert_eq!(close.reason(), b"E_LIMIT_EXCEEDED", "refusal reason");
        }
        Err(other) => panic!("expected an application close, got {other:?}"),
        Ok(_) => panic!("a refused request must not connect"),
    }
    Ok(())
}
