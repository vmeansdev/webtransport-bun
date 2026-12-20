//! `try_accept` ends with `None` once the endpoint can accept no more.

#![cfg(all(feature = "quinn", feature = "self-signed"))]

use anyhow::Result;
use std::time::Duration;
use wtransport::Endpoint;
use wtransport::Identity;
use wtransport::ServerConfig;
use wtransport::VarInt;

#[tokio::test]
async fn try_accept_returns_none_after_the_endpoint_closes() -> Result<()> {
    let config = ServerConfig::builder()
        .with_bind_default(0)
        .with_identity(Identity::self_signed(["localhost"])?)
        .build();
    let server = Endpoint::server(config)?;
    server.close(VarInt::from_u32(0), b"closed");
    let next = tokio::time::timeout(Duration::from_secs(5), server.try_accept())
        .await
        .expect("try_accept must finish within five seconds");
    assert!(next.is_none(), "a closed endpoint accepts nothing");
    Ok(())
}

/// The QUIC endpoint closed underneath the wrapper ends `try_accept` the same way.
#[tokio::test]
async fn try_accept_returns_none_after_the_quic_endpoint_closes() -> Result<()> {
    let config = ServerConfig::builder()
        .with_bind_default(0)
        .with_identity(Identity::self_signed(["localhost"])?)
        .build();
    let server = Endpoint::server(config)?;
    let quic = server.quic_endpoint().clone();
    let pending = tokio::spawn(async move { server.try_accept().await.is_none() });
    quic.close(0u32.into(), b"closed");
    let ended = tokio::time::timeout(Duration::from_secs(5), pending)
        .await
        .expect("try_accept must finish within five seconds")?;
    assert!(ended, "a closed QUIC endpoint accepts nothing");
    Ok(())
}
