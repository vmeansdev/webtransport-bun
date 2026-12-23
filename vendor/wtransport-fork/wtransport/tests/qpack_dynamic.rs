//! End-to-end coverage for offering a QPACK dynamic table.
//!
//! Offering one adds two things to a connection: this endpoint opens a decoder stream,
//! and it reads the peer's encoder stream instead of discarding it. Both are critical
//! streams, so getting either wrong takes the connection down rather than degrading
//! quietly — which is what these tests watch for.

#![cfg(all(feature = "dangerous-configuration", feature = "self-signed"))]

use anyhow::Result;
use std::time::Duration;
use wtransport::endpoint::endpoint_side::Server;
use wtransport::ClientConfig;
use wtransport::Connection;
use wtransport::Endpoint;
use wtransport::Identity;
use wtransport::ServerConfig;

fn server_endpoint(capacity: u64) -> Result<Endpoint<Server>> {
    let config = ServerConfig::builder()
        .with_bind_default(0)
        .with_identity(Identity::self_signed(["localhost", "127.0.0.1", "::1"])?)
        .qpack_max_table_capacity(capacity)
        .build();
    Ok(Endpoint::server(config)?)
}

async fn connected(server_capacity: u64, client_capacity: u64) -> Result<(Connection, Connection)> {
    let server = server_endpoint(server_capacity)?;
    let url = format!("https://localhost:{}", server.local_addr()?.port());
    let client = Endpoint::client(
        ClientConfig::builder()
            .with_bind_default()
            .with_no_cert_validation()
            .qpack_max_table_capacity(client_capacity)
            .build(),
    )?;
    tokio::time::timeout(Duration::from_secs(5), async {
        let (client, peer) = tokio::join!(client.connect(url), async {
            server.accept().await.await?.accept().await
        });
        Ok((client?, peer?))
    })
    .await
    .expect("both QPACK endpoints must establish within five seconds")
}

async fn echo(client: &Connection, peer: &Connection, message: &[u8]) -> Result<Vec<u8>> {
    tokio::time::timeout(Duration::from_secs(5), async {
        let (mut send, mut recv) = client.open_bi().await?.await?;
        send.write_all(message).await?;
        send.finish().await?;

        let (mut peer_send, mut peer_recv) = peer.accept_bi().await?;
        let mut buffer = vec![0; message.len()];
        peer_recv.read_exact(&mut buffer).await?;
        assert_eq!(buffer, message, "QPACK request bytes");
        assert_eq!(peer_recv.read(&mut [0]).await?, None, "QPACK request FIN");
        peer_send.write_all(&buffer).await?;
        peer_send.finish().await?;

        let mut echoed = vec![0; message.len()];
        recv.read_exact(&mut echoed).await?;
        assert_eq!(recv.read(&mut [0]).await?, None, "QPACK response FIN");
        Ok(echoed)
    })
    .await
    .expect("QPACK echo must finish within five seconds")
}

/// Observe the encoder instruction independently of the library's QPACK codec.
/// Echo alone would also succeed if dynamic compression were disabled.
#[cfg(feature = "quinn")]
#[tokio::test]
async fn wire_capacity_matches_the_peer_offer() -> Result<()> {
    // A three-byte instruction for 4096 and four bytes for 65536.
    probe_capacity(65536, &[0, 4, 3, 1, 0x50, 0], &[0x3f, 0xe1, 0x1f]).await?;
    probe_capacity(4096, &[0, 4, 5, 1, 0x80, 1, 0, 0], &[0x3f, 0xe1, 0xff, 3]).await
}

#[cfg(feature = "quinn")]
async fn probe_capacity(local: u64, settings: &[u8], expected: &[u8]) -> Result<()> {
    let server = server_endpoint(local)?;
    let config = ClientConfig::builder()
        .with_bind_default()
        .with_no_cert_validation()
        .build();
    let mut client = quinn::Endpoint::client("127.0.0.1:0".parse()?)?;
    client.set_default_client_config(config.quic_config().clone());
    let addr = ([127, 0, 0, 1], server.local_addr()?.port()).into();
    let probe = async {
        let conn = client.connect(addr, "localhost")?.await?;
        let mut control = conn.open_uni().await?;
        // HTTP/3 control stream type, SETTINGS frame, QPACK capacity.
        control.write_all(settings).await?;
        // Encoder stream, capacity 64 and one literal insertion "x: y".
        let mut encoder = conn.open_uni().await?;
        encoder
            .write_all(&[2, 0x3f, 33, 0x41, b'x', 1, b'y'])
            .await?;
        let mut types = Vec::new();
        let mut streams = Vec::new();
        for _ in 0..3 {
            let mut stream = conn.accept_uni().await?;
            let mut kind = [0];
            stream.read_exact(&mut kind).await?;
            types.push(kind[0]);
            if kind == [2] {
                // RFC 9204 §4.3.1, five-bit prefix followed by capacity - 31.
                // Compare as bytes arrive. A smaller capacity can have a shorter
                // encoding and need not be followed by another instruction.
                for &byte in expected {
                    let mut received = [0];
                    stream.read_exact(&mut received).await?;
                    assert_eq!(received, [byte], "peer capacity instruction");
                }
            } else if kind == [3] {
                let mut increment = [0];
                stream.read_exact(&mut increment).await?;
                assert_eq!(increment, [1], "feedback for one QPACK insertion");
            }
            streams.push(stream);
        }
        types.sort_unstable();
        assert_eq!(types, [0, 2, 3], "control, encoder and decoder streams");
        Ok(())
    };
    tokio::time::timeout(Duration::from_secs(5), async {
        tokio::select! {
            result = probe => result,
            result = async { server.accept().await.await } => {
                result?;
                anyhow::bail!("unexpected CONNECT before the wire probe")
            }
        }
    })
    .await
    .expect("QPACK wire probe must complete within five seconds")
}

/// A session established between two endpoints that both offer a table, with the extra
/// QPACK streams open on either side, behaves exactly like one that offers none.
#[tokio::test]
async fn a_session_works_with_a_dynamic_table_on_both_sides() -> Result<()> {
    let (client, session) = connected(4096, 4096).await?;

    assert_eq!(echo(&client, &session, b"hello").await?, b"hello");

    // The connection is still healthy a moment later: nothing on the new streams has
    // taken it down in the background.
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(echo(&client, &session, b"still here").await?, b"still here");

    Ok(())
}

/// An endpoint offering a table interoperates with one that does not, in either
/// direction: the offer is not a requirement on the peer.
#[tokio::test]
async fn a_dynamic_table_interoperates_with_a_peer_without_one() -> Result<()> {
    let (client, session) = connected(4096, 0).await?;

    assert_eq!(echo(&client, &session, b"hello").await?, b"hello");

    let (client, session) = connected(0, 4096).await?;

    assert_eq!(echo(&client, &session, b"hello").await?, b"hello");

    Ok(())
}

/// Echo remains usable across an asymmetric offer. The raw peer test above
/// separately verifies the capacity instruction.
#[tokio::test]
async fn an_encoder_sizes_its_table_from_the_peers_capacity() -> Result<()> {
    let (client, session) = connected(65536, 4096).await?;

    // The response has been encoded and its inserts written by now. Give the client a
    // moment to read them, then confirm it did not object to any of it.
    assert_eq!(echo(&client, &session, b"hello").await?, b"hello");

    tokio::time::sleep(Duration::from_millis(200)).await;

    assert_eq!(echo(&client, &session, b"still here").await?, b"still here");

    Ok(())
}

/// The same, with the smaller table on the server, so neither ordering of the two
/// capacities is the one that happens to work.
#[tokio::test]
async fn peers_may_offer_tables_of_different_sizes() -> Result<()> {
    let (client, session) = connected(4096, 65536).await?;

    assert_eq!(echo(&client, &session, b"hello").await?, b"hello");

    tokio::time::sleep(Duration::from_millis(200)).await;

    assert_eq!(echo(&client, &session, b"still here").await?, b"still here");

    Ok(())
}
