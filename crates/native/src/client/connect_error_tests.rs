//! The final wire message of every connect failure branch, recorded before the
//! connect chain carried `WtError` and pinned since (proposal P4 4.1).

use super::{map_connecting_error, run_connect};
use crate::error::WtError;
use serde_json::json;
use wtransport::error::ConnectingError;

/// What `connect` hands JavaScript for a failed connect.
fn wire(error: WtError) -> String {
    crate::napi_error::IntoNapi::into_napi(error).reason
}

fn peer_close(code: quinn_proto::TransportErrorCode) -> ConnectingError {
    ConnectingError::ConnectionError(
        wtransport::quinn::ConnectionError::ConnectionClosed(quinn_proto::ConnectionClose {
            error_code: code,
            frame_type: None,
            reason: bytes::Bytes::new(),
        })
        .into(),
    )
}

fn transport_failure(code: quinn_proto::TransportErrorCode, reason: &str) -> ConnectingError {
    ConnectingError::ConnectionError(
        wtransport::quinn::ConnectionError::TransportError(quinn_proto::TransportError {
            code,
            frame: None,
            reason: reason.to_string(),
        })
        .into(),
    )
}

async fn connect_failure(url: &str, opts: serde_json::Value) -> String {
    let client = super::parse_client_limits(&opts).expect("valid limits");
    match run_connect(url, opts, client).await {
        Ok(_) => panic!("connect to {url} must fail"),
        Err(error) => wire(error),
    }
}

#[tokio::test]
async fn every_connect_failure_keeps_its_wire_message() {
    // Bound and silent: a handshake against it can only time out.
    let silent = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
    let silent_url = format!("https://{}/", silent.local_addr().unwrap());
    let quick = |extra: serde_json::Value| {
        let mut opts =
            json!({"tls": {"insecureSkipVerify": true}, "limits": {"handshakeTimeoutMs": 100}});
        for (k, v) in extra.as_object().unwrap() {
            opts[k] = v.clone();
        }
        opts
    };
    let options: [(&str, &str, serde_json::Value, &str); 9] = [
        (
            "URL parse",
            "not a url",
            json!({}),
            "E_INVALID_ARGUMENT: invalid URL: relative URL without a base",
        ),
        (
            "pooling conflict",
            "https://127.0.0.1:1/",
            json!({"allowPooling": true, "enable0Rtt": true}),
            "E_UNSUPPORTED_ARGUMENT: enable0Rtt cannot be used with allowPooling=true",
        ),
        (
            "qpack",
            "https://127.0.0.1:1/",
            json!({"qpackMaxTableCapacity": "x"}),
            "E_INVALID_ARGUMENT: qpackMaxTableCapacity must be a non-negative integer",
        ),
        (
            "congestion",
            "https://127.0.0.1:1/",
            json!({"congestionControl": "bogus"}),
            "E_INVALID_ARGUMENT: congestionControl must be \"default\", \"throughput\", or \"low-latency\", got \"bogus\"",
        ),
        (
            "certificate hashes",
            "https://127.0.0.1:1/",
            json!({"serverCertificateHashes": [{"algorithm": "md5", "value": "AA=="}]}),
            "E_UNSUPPORTED_ARGUMENT: serverCertificateHashes only supports algorithm \"sha-256\", got \"md5\"",
        ),
        (
            "SNI",
            "https://127.0.0.1:1/",
            json!({"tls": {"serverName": "bad name"}}),
            "E_INVALID_ARGUMENT: invalid serverName for SNI: bad name",
        ),
        (
            "handshake timeout",
            &silent_url,
            quick(json!({})),
            "E_HANDSHAKE_TIMEOUT",
        ),
        (
            "pooled handshake timeout",
            &silent_url,
            quick(json!({"allowPooling": true})),
            "E_HANDSHAKE_TIMEOUT",
        ),
        (
            "0-RTT handshake timeout",
            &silent_url,
            quick(json!({"enable0Rtt": true})),
            "E_HANDSHAKE_TIMEOUT",
        ),
    ];
    for (branch, url, opts, expected) in options {
        let got = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            connect_failure(url, opts),
        )
        .await
        .unwrap_or_else(|_| panic!("{branch}: connect did not settle"));
        assert_eq!(got, expected, "{branch}");
    }
}

/// The first trust store read can outlast a short handshake timeout, so a bad
/// serverName must not wait for it. The store is process-wide, so this runs
/// alone in a child process.
#[test]
fn an_invalid_server_name_is_refused_before_the_trust_store_is_read() {
    if std::env::var_os("WT_TEST_DIAGNOSTIC_CHILD").is_none() {
        let mut command = std::process::Command::new(std::env::current_exe().unwrap());
        command.env("WT_TEST_DIAGNOSTIC_CHILD", "1");
        crate::lib_tests::run_exact_child(
            command,
            std::thread::current().name().unwrap(),
            std::time::Duration::from_secs(30),
        )
        .unwrap_or_else(|reason| panic!("{reason}"));
        return;
    }
    assert!(
        !super::tls::platform_root_store_parsed(),
        "the child parsed the store before the connect"
    );
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    let opts = json!({"tls": {"serverName": "127.0.0.1"}});
    let client = super::parse_client_limits(&opts).expect("valid limits");
    let first_poll = runtime.block_on(async {
        let mut connect = std::pin::pin!(run_connect("https://localhost:1/", opts, client));
        std::future::poll_fn(|cx| std::task::Poll::Ready(connect.as_mut().poll(cx))).await
    });
    let std::task::Poll::Ready(Err(error)) = first_poll else {
        panic!("the refusal waited for the trust store");
    };
    assert_eq!(
        wire(error),
        "E_INVALID_ARGUMENT: invalid serverName for SNI: 127.0.0.1"
    );
    assert!(
        !super::tls::platform_root_store_parsed(),
        "the refused connect read the trust store"
    );
}

#[test]
fn every_handshake_failure_keeps_its_wire_message() {
    use quinn_proto::TransportErrorCode as T;
    let cases: [(&str, ConnectingError, &str); 6] = [
        (
            "TLS",
            transport_failure(T::crypto(48), "invalid peer certificate: UnknownIssuer"),
            "E_TLS: TLS handshake failed: QUIC protocol error: invalid peer certificate: UnknownIssuer (code: 304)",
        ),
        (
            "session rejected",
            ConnectingError::SessionRejected,
            "E_RATE_LIMITED: server rejected WebTransport session request",
        ),
        (
            "connection refused",
            peer_close(T::CONNECTION_REFUSED),
            "E_LIMIT_EXCEEDED: server refused the connection (admission limit; retry with backoff)",
        ),
        (
            "application close in handshake",
            peer_close(T::APPLICATION_ERROR),
            "E_SESSION_CLOSED: the server closed the connection during the handshake",
        ),
        (
            "protocol violation",
            transport_failure(T::PROTOCOL_VIOLATION, "bad frame"),
            "E_INTERNAL: codeless: QUIC protocol error: bad frame (code: 10)",
        ),
        (
            "DNS lookup",
            ConnectingError::DnsLookup(std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                "Connection timed out (os error 110)",
            )),
            // The text rule kept by the 4.3 exception: a DNS timeout reads as
            // an idle timeout.
            "E_SESSION_IDLE_TIMEOUT: cannot resolve domain: Connection timed out (os error 110)",
        ),
    ];
    for (branch, error, expected) in cases {
        assert_eq!(wire(map_connecting_error(error)), expected, "{branch}");
    }
}

#[test]
fn local_io_failures_keep_their_wire_message() {
    // Plain io errors (Endpoint::client, the root preload) enter as foreign.
    let foreign = |e: std::io::Error| WtError::foreign(e.to_string());
    let cases: [(&str, WtError, &str); 2] = [
        (
            "endpoint bind",
            foreign(std::io::Error::new(
                std::io::ErrorKind::AddrInUse,
                "Address already in use (os error 48)",
            )),
            "E_INTERNAL: codeless: Address already in use (os error 48)",
        ),
        (
            "platform root preload join",
            foreign(std::io::Error::other(
                "E_INTERNAL: reading the platform root certificates failed: task 7 panicked",
            )),
            "E_INTERNAL: reading the platform root certificates failed: task 7 panicked",
        ),
    ];
    for (branch, error, expected) in cases {
        assert_eq!(wire(error), expected, "{branch}");
    }
}

/// Every leading-code text a connect helper returns prints back unchanged, the
/// bare code included, with no `codeless:` marker added to `E_INTERNAL`.
#[test]
fn wire_text_from_connect_helpers_round_trips() {
    for text in [
        "E_INVALID_ARGUMENT: invalid URL: relative URL without a base",
        "E_INTERNAL: reading the platform root certificates failed: task 7 panicked",
        "E_UNSUPPORTED_ARGUMENT: enable0Rtt cannot be used with allowPooling=true",
        "E_INTERNAL: codeless: already marked",
        "E_HANDSHAKE_TIMEOUT",
    ] {
        assert_eq!(WtError::from_wire(text.to_string()).to_string(), text);
        assert_eq!(crate::error::upstream_error_message(text), text);
    }
    let unmarked = WtError::from_wire("plain text".to_string()).to_string();
    assert_eq!(unmarked, "E_INTERNAL: codeless: plain text");
}
