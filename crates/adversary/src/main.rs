//! Adversarial QUIC/H3 client for hardening the webtransport-bun addon server.
//!
//! Unlike the wtransport-based reference clients, this drives quinn directly so
//! it can send input the library client would never produce: malformed H3
//! control/request streams, invalid frame types, truncated CONNECTs, stream and
//! connection floods, and garbage datagrams. The goal is to prove the addon
//! server never panics, hangs, or leaks — it just rejects the junk and keeps
//! serving legitimate clients.
//!
//! Usage: `adversary <ip:port> [server_name]`. Exits 0 once all attacks are
//! sent (the server, not this process, is the system under test), 2 on
//! invalid arguments, and 3 if any of its own flood tasks panicked.

#![forbid(unsafe_code)]
#![expect(
    clippy::print_stdout,
    clippy::print_stderr,
    reason = "CLI output is the tool's interface; adversarial-protocol.test.ts matches its lines exactly"
)]

mod scenarios;

use std::net::{Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use quinn::crypto::rustls::{NoInitialCipherSuite, QuicClientConfig};
use quinn::{ClientConfig, Endpoint};
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{DigitallySignedStruct, SignatureScheme};
use tokio::time::timeout;

use scenarios::{
    connection_flood, datagram_abuse, half_open_storm, malformed_h3_request_streams,
    malformed_h3_uni_streams, reset_storm, stream_flood,
};

/// wtransport / HTTP-3 ALPN. The addon server only advertises this token, so we
/// must offer it to complete the TLS handshake before abusing the H3 layer.
const ALPN_H3: &[u8] = b"h3";

#[tokio::main(flavor = "multi_thread", worker_threads = 2)]
async fn main() {
    let mut args = std::env::args().skip(1);
    let addr = match parse_target(args.next()) {
        Ok(addr) => addr,
        Err(message) => {
            eprintln!("{message}");
            std::process::exit(2);
        }
    };
    let server_name = args.next().unwrap_or_else(|| "localhost".to_string());

    if rustls::crypto::ring::default_provider()
        .install_default()
        .is_err()
    {
        // Another init already set the provider; harmless.
    }

    let endpoint = match build_endpoint() {
        Ok(ep) => ep,
        Err(e) => {
            eprintln!("adversary: failed to build endpoint: {e}");
            std::process::exit(2);
        }
    };

    // Attack 1: connection flood — many concurrent handshakes to trip the
    // handshake rate limiter without any well-formed H3 traffic.
    let panicked = connection_flood(&endpoint, addr, &server_name, 40).await;
    if panicked > 0 {
        eprintln!("adversary: {panicked} flood tasks panicked");
    }

    // Attacks 2-6 run over a single "victim" connection that completes the
    // QUIC/TLS handshake but then sends only hostile H3.
    let connecting = client_config()
        .map_err(|e| e.to_string())
        .and_then(|config| {
            endpoint
                .connect_with(config, addr, &server_name)
                .map_err(|e| e.to_string())
        });
    let connecting = match connecting {
        Ok(connecting) => connecting,
        Err(e) => {
            eprintln!("adversary: invalid connect params: {e}");
            std::process::exit(2);
        }
    };
    match timeout(Duration::from_secs(6), connecting).await {
        Ok(Ok(conn)) => {
            malformed_h3_uni_streams(&conn).await;
            malformed_h3_request_streams(&conn).await;
            stream_flood(&conn, 400).await;
            datagram_abuse(&conn).await;
            reset_storm(&conn).await;
            // Give the server a beat to process buffered stream/datagram data
            // before we tear the connection down.
            tokio::time::sleep(Duration::from_millis(400)).await;
            conn.close(0u32.into(), b"adversary-done");
        }
        Ok(Err(e)) => eprintln!("adversary: victim connect failed: {e}"),
        Err(_) => eprintln!("adversary: victim connect timed out"),
    }

    // Attack 7: half-open handshakes — connect then immediately abandon.
    half_open_storm(&endpoint, addr, &server_name, 20).await;

    endpoint.wait_idle().await;
    println!("adversary: all attacks sent");
    std::process::exit(if panicked > 0 { 3 } else { 0 });
}

/// The `<ip:port>` argument, defaulting to the local test server.
fn parse_target(arg: Option<String>) -> Result<SocketAddr, String> {
    let arg = arg.unwrap_or_else(|| "127.0.0.1:4433".to_string());
    arg.parse()
        .map_err(|e| format!("adversary: first arg must be <ip:port>, got {arg:?}: {e}"))
}

fn build_endpoint() -> Result<Endpoint, Box<dyn std::error::Error>> {
    let bind: SocketAddr = (Ipv4Addr::UNSPECIFIED, 0).into();
    let mut endpoint = Endpoint::client(bind)?;
    endpoint.set_default_client_config(client_config()?);
    Ok(endpoint)
}

/// A fresh config per connection, as before: sharing one would share its TLS
/// resumption store, and the flood must not resume earlier sessions.
fn client_config() -> Result<ClientConfig, NoInitialCipherSuite> {
    let mut crypto = rustls::ClientConfig::builder()
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(SkipServerVerification))
        .with_no_client_auth();
    crypto.alpn_protocols = vec![ALPN_H3.to_vec()];
    let quic = QuicClientConfig::try_from(crypto)?;
    Ok(ClientConfig::new(Arc::new(quic)))
}

/// Accepts any server certificate. This client is only ever pointed at a
/// loopback test server; it must complete the handshake to reach the H3 layer.
#[derive(Debug)]
struct SkipServerVerification;

impl ServerCertVerifier for SkipServerVerification {
    fn verify_server_cert(
        &self,
        _end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        _message: &[u8],
        _cert: &CertificateDer<'_>,
        _dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        Ok(HandshakeSignatureValid::assertion())
    }

    fn verify_tls13_signature(
        &self,
        _message: &[u8],
        _cert: &CertificateDer<'_>,
        _dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        Ok(HandshakeSignatureValid::assertion())
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        vec![
            SignatureScheme::RSA_PKCS1_SHA256,
            SignatureScheme::RSA_PSS_SHA256,
            SignatureScheme::ECDSA_NISTP256_SHA256,
            SignatureScheme::ED25519,
        ]
    }
}

#[cfg(test)]
mod tests {
    use super::parse_target;

    #[test]
    fn the_target_is_an_ip_and_port_or_a_message() {
        assert_eq!(
            parse_target(None),
            Ok(([127, 0, 0, 1], 4433).into()),
            "the default target"
        );
        assert_eq!(
            parse_target(Some("10.0.0.2:9".into())),
            Ok(([10, 0, 0, 2], 9).into())
        );
        let message = parse_target(Some("not-an-addr".into())).expect_err("refused");
        assert!(
            message.starts_with("adversary: first arg must be <ip:port>, got \"not-an-addr\""),
            "{message}"
        );
    }
}
