//! Unit tests for the native WebTransport client.

use super::{
    CLIENT_DATAGRAM_RECV_CAPACITY, CLIENT_HANDLE_REGISTRY, ClientDatagramReadState, ClientMetrics,
    ClientSessionHandle, CongestionControlMode, DATAGRAM_BATCH_MAX, ForwarderDoneGuard,
    build_client_tls_config, build_quic_transport_config, build_root_cert_store,
    build_wtransport_client_config, clamp_client_batch_max, client_bind_config,
    config::ClientTransportOptions, congestion_controller_label, handle_connect_callback_status,
    insert_registry_entry, mark_client_closed_and_notify, parse_client_limits,
    parse_client_options, parse_congestion_control, parse_qpack_max_table_capacity,
    platform_root_certs, remove_registry_entry, run_client_datagram_forwarder,
    settle_client_receive_accounting_after_close, try_reserve_client_queued_bytes,
};
use serde_json::json;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};

fn connecting_error_message(err: wtransport::error::ConnectingError) -> String {
    super::map_connecting_error(err).to_string()
}

fn transport_failure(
    code: quinn_proto::TransportErrorCode,
    reason: &str,
) -> wtransport::error::ConnectingError {
    wtransport::error::ConnectingError::ConnectionError(
        wtransport::quinn::ConnectionError::TransportError(quinn_proto::TransportError {
            code,
            frame: None,
            reason: reason.to_string(),
        })
        .into(),
    )
}

fn peer_close(code: quinn_proto::TransportErrorCode) -> wtransport::error::ConnectingError {
    wtransport::error::ConnectingError::ConnectionError(
        wtransport::quinn::ConnectionError::ConnectionClosed(quinn_proto::ConnectionClose {
            error_code: code,
            frame_type: None,
            reason: bytes::Bytes::new(),
        })
        .into(),
    )
}

#[test]
fn effective_max_datagram_size_is_the_smaller_of_config_and_path() {
    use super::effective_max_datagram_size;
    assert_eq!(effective_max_datagram_size(1200, None), 1200);
    assert_eq!(effective_max_datagram_size(1200, Some(1413)), 1200);
    assert_eq!(effective_max_datagram_size(1200, Some(900)), 900);
    assert_eq!(effective_max_datagram_size(usize::MAX, None), u32::MAX);
    #[cfg(target_pointer_width = "64")]
    assert_eq!(
        effective_max_datagram_size(u32::MAX as usize + 1, None),
        u32::MAX
    );
}

#[test]
fn pooling_refuses_pinning_and_0rtt_as_unsupported() {
    use super::check_pooling_compatibility;
    assert_eq!(check_pooling_compatibility(false, true, true), Ok(()));
    assert_eq!(check_pooling_compatibility(true, false, false), Ok(()));
    let pinned = check_pooling_compatibility(true, true, false).unwrap_err();
    assert!(pinned.starts_with("E_UNSUPPORTED_ARGUMENT: serverCertificateHashes"));
    let early = check_pooling_compatibility(true, false, true).unwrap_err();
    assert!(early.starts_with("E_UNSUPPORTED_ARGUMENT: enable0Rtt"));
}

#[test]
fn certificate_failures_map_to_e_tls() {
    // Local verification failure: rustls rejects the peer certificate and
    // quinn closes with CRYPTO_ERROR(bad_certificate / unknown_ca).
    for alert in [42u8, 48] {
        let msg = connecting_error_message(transport_failure(
            quinn_proto::TransportErrorCode::crypto(alert),
            "invalid peer certificate: UnknownIssuer",
        ));
        assert!(msg.starts_with("E_TLS: "), "{msg}");
        assert!(msg.contains("UnknownIssuer"), "{msg}");
    }
    // A TLS alert from the server (no certificate for the requested SNI).
    let msg = connecting_error_message(peer_close(quinn_proto::TransportErrorCode::crypto(40)));
    assert!(msg.starts_with("E_TLS: "), "{msg}");
}

#[test]
fn non_tls_connect_failures_keep_their_codes() {
    let refused = connecting_error_message(peer_close(
        quinn_proto::TransportErrorCode::CONNECTION_REFUSED,
    ));
    assert!(refused.starts_with("E_LIMIT_EXCEEDED: "), "{refused}");
    let closed_early = connecting_error_message(peer_close(
        quinn_proto::TransportErrorCode::APPLICATION_ERROR,
    ));
    assert!(
        closed_early.starts_with("E_SESSION_CLOSED: "),
        "{closed_early}"
    );
    let rejected = connecting_error_message(wtransport::error::ConnectingError::SessionRejected);
    assert!(rejected.starts_with("E_RATE_LIMITED: "), "{rejected}");
    // A protocol violation is not a TLS failure and stays codeless (the
    // TypeScript layer reports codeless errors as E_INTERNAL).
    let failure = transport_failure(
        quinn_proto::TransportErrorCode::PROTOCOL_VIOLATION,
        "bad frame",
    );
    let original = failure.to_string();
    let proto = super::map_connecting_error(failure);
    assert_eq!(proto.code, crate::error::WtCode::EInternal, "{proto}");
    assert_eq!(
        proto.to_string(),
        format!("E_INTERNAL: codeless: {original}")
    );
}

#[test]
fn wait_until_drained_returns_as_soon_as_nothing_is_pending() {
    use std::sync::atomic::AtomicUsize;
    let pending = Arc::new(AtomicUsize::new(2));
    let drainer = Arc::clone(&pending);
    let t = std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(20));
        drainer.store(0, Ordering::Release);
    });
    let started = std::time::Instant::now();
    let left = super::wait_until_drained(
        || pending.load(Ordering::Acquire),
        std::time::Duration::from_secs(5),
    );
    assert_eq!(left, 0);
    assert!(started.elapsed() < std::time::Duration::from_secs(2));
    t.join().unwrap();
}

#[test]
fn wait_until_drained_gives_up_at_the_timeout_and_reports_what_is_left() {
    let started = std::time::Instant::now();
    let left = super::wait_until_drained(|| 3, std::time::Duration::from_millis(30));
    assert_eq!(left, 3);
    let elapsed = started.elapsed();
    assert!(elapsed >= std::time::Duration::from_millis(30));
    assert!(elapsed < std::time::Duration::from_secs(2));
}
use std::sync::{Arc, Mutex};
use tokio::sync::{Mutex as TokioMutex, Notify, mpsc, watch};
use tokio::time::{Duration, timeout};

/// Every wait in these tests is bounded; a hang is a failure, not a stall.
const BOUND: Duration = Duration::from_secs(1);
/// Comfortably past the terminal task's own 1s forwarder wait, so a test
/// that exercises the full teardown sequence still fails rather than hangs.
const TEARDOWN_BOUND: Duration = Duration::from_secs(5);
const PAYLOAD: usize = 8;

/// A detached handle plus the plumbing a datagram test needs. Handles built
/// here have no transport, so `initiate_close` exercises exactly the local
/// close origin: sticky flag, lifecycle notify, close watch.
struct DatagramTestHarness {
    handle: ClientSessionHandle,
    /// `Option` so a test can drop every sender and turn the empty queue
    /// into a genuine EOF.
    dgram_recv_tx: Option<mpsc::Sender<bytes::Bytes>>,
    rx: Arc<TokioMutex<mpsc::Receiver<bytes::Bytes>>>,
    metrics: Arc<ClientMetrics>,
    closed: Arc<AtomicBool>,
    lifecycle_notify: Arc<Notify>,
    budget_bytes: u64,
    _close_rx: watch::Receiver<(u32, String)>,
}

impl DatagramTestHarness {
    fn new(id: &str, recv_capacity: usize, budget_bytes: u64) -> Self {
        let (dgram_send_tx, _dgram_send_rx) = mpsc::channel::<Vec<u8>>(recv_capacity);
        let (dgram_recv_tx, dgram_recv_rx) = mpsc::channel::<bytes::Bytes>(recv_capacity);
        let (open_bi_tx, _open_bi_rx) = mpsc::channel(1);
        let (open_uni_tx, _open_uni_rx) = mpsc::channel(1);
        let (accept_bi_tx, _accept_bi_rx) = mpsc::channel(1);
        let (accept_uni_tx, _accept_uni_rx) = mpsc::channel(1);
        let (close_tx, close_rx) = watch::channel((0u32, String::new()));
        let rx = Arc::new(TokioMutex::new(dgram_recv_rx));
        let metrics = Arc::new(ClientMetrics::default());
        let closed = Arc::new(AtomicBool::new(false));
        let lifecycle_notify = Arc::new(Notify::new());
        let handle = ClientSessionHandle {
            id: id.to_string(),
            peer_ip: "127.0.0.1".to_string(),
            peer_port: 4433,
            dgram_send_tx,
            dgram_recv_rx: Arc::clone(&rx),
            datagram_budget_bytes: budget_bytes,
            backpressure_timeout_ms: 50,
            max_datagram_size: 1200,
            stream_open_bi_tx: open_bi_tx,
            stream_open_uni_tx: open_uni_tx,
            stream_accept_bi_tx: accept_bi_tx,
            stream_accept_uni_tx: accept_uni_tx,
            close_tx: Arc::new(close_tx),
            client_metrics: Arc::clone(&metrics),
            closed: Arc::clone(&closed),
            datagram_lifecycle_notify: Arc::clone(&lifecycle_notify),
            transport: Arc::default(),
            send_line: Arc::default(),
            zero_rtt: None,
        };
        Self {
            handle,
            dgram_recv_tx: Some(dgram_recv_tx),
            rx,
            metrics,
            closed,
            lifecycle_notify,
            budget_bytes,
            _close_rx: close_rx,
        }
    }

    fn read_state(&self) -> ClientDatagramReadState {
        self.handle.datagram_read_state()
    }

    fn sender(&self) -> &mpsc::Sender<bytes::Bytes> {
        self.dgram_recv_tx.as_ref().expect("sender still held")
    }

    /// Drop every sender, which is what makes an empty queue report EOF.
    fn close_senders(&mut self) {
        self.dgram_recv_tx = None;
    }

    fn queued_bytes(&self) -> u64 {
        self.metrics.queued_bytes.load(Ordering::Relaxed)
    }

    /// Enqueue exactly as the forwarder does: charge, then hand over.
    fn charge_and_enqueue(&self, bytes: bytes::Bytes) {
        assert!(
            try_reserve_client_queued_bytes(&self.metrics, self.budget_bytes, bytes.len() as u64),
            "test budget too small to charge {} bytes",
            bytes.len()
        );
        self.sender()
            .try_send(bytes)
            .expect("test receive channel had a free slot");
    }

    /// `queued_bytes` is one counter shared with the send direction, so
    /// settle assertions poll within a bound rather than reading once.
    async fn assert_queued_bytes_settles_to(&self, expected: u64) {
        let deadline = tokio::time::Instant::now() + BOUND;
        loop {
            let observed = self.queued_bytes();
            if observed == expected {
                return;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "queued_bytes settled at {observed}, expected {expected}"
            );
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }
}

fn payload(tag: u8) -> bytes::Bytes {
    bytes::Bytes::from(vec![tag; PAYLOAD])
}

// serverCertificateHashes replaces PKI chain validation, so its verifier
// must build even when the platform root store is empty. Handshake
// signatures are still verified directly by the explicit ring provider.
#[test]
fn pinned_hash_tls_config_builds_without_default_provider() {
    let root_store = std::sync::Arc::new(rustls::RootCertStore::empty());
    let cfg = build_client_tls_config(root_store, false, &[[0u8; 32]])
        .expect("pinned-hash TLS config must build without a provider panic");
    assert_eq!(
        cfg.alpn_protocols,
        [wtransport::proto::WEBTRANSPORT_ALPN.to_vec()]
    );
}

// The public idle floor is 1000 ms. Exercise defensive internal inputs
// separately and observe the actual values passed to the pinned transport.
#[test]
fn client_transport_keeps_the_configured_idle_timeout_and_clamps_pings() {
    let limits = crate::limits::Limits::default();
    for (idle, keep, timeout, ping) in [
        (30_000, 10_000, "Some(30000)", "Some(10s)"),
        (24_000, 9_000, "Some(24000)", "Some(9s)"),
        (12_000, 10_000, "Some(12000)", "Some(6s)"),
        (12_000, 0, "Some(12000)", "None"),
        (0, 5_000, "Some(30000)", "None"),
        (u64::MAX, 0, "None", "None"),
    ] {
        let config =
            build_quic_transport_config(CongestionControlMode::Default, idle, keep, &limits);
        let wire = format!("{config:?}");
        assert!(
            wire.contains(&format!("max_idle_timeout: {timeout},")),
            "{wire}"
        );
        assert!(
            wire.contains(&format!("keep_alive_interval: {ping},")),
            "{wire}"
        );
    }
    let zero = build_quic_transport_config(CongestionControlMode::Throughput, 0, 0, &limits);
    assert!(format!("{zero:?}").contains("max_idle_timeout: Some(30000),"));
    // Preserve the extreme-value construction check across congestion modes.
    for mode in [
        CongestionControlMode::Throughput,
        CongestionControlMode::LowLatency,
    ] {
        let config = build_quic_transport_config(mode, u64::MAX, u64::MAX, &limits);
        assert!(format!("{config:?}").contains("max_idle_timeout: None,"));
    }
}

#[test]
fn abandoned_client_streams_warn_on_the_first_release_and_count_every_release() {
    let (tx, mut rx) = tokio::sync::mpsc::channel(4);
    let channel = crate::client_log::ClientLogChannel::for_tests(tx, false);
    let metrics = ClientMetrics {
        log: Some(channel.for_session("s", "127.0.0.1", 443)),
        ..Default::default()
    };
    metrics.record_stream_abandoned();
    let warning = rx.try_recv().expect("first release");
    assert_eq!(warning.level, crate::LogLevel::Warn);
    assert!(warning.msg.contains("garbage collection"));
    assert!(warning.msg.contains("streamsAbandoned"));
    assert!(
        warning.session_id.is_none() && warning.peer_ip.is_none() && warning.peer_port.is_none()
    );
    assert_eq!(metrics.streams_abandoned.load(Ordering::Relaxed), 1);
    metrics.record_stream_abandoned();
    assert!(matches!(
        rx.try_recv(),
        Err(tokio::sync::mpsc::error::TryRecvError::Empty)
    ));
    assert_eq!(metrics.streams_abandoned.load(Ordering::Relaxed), 2);
}

#[tokio::test]
async fn a_client_endpoint_for_an_ipv4_destination_binds_an_ipv4_socket() {
    // The dual-stack ephemeral draw can be handed a port an IPv4 socket already
    // owns, and a client on such a port never receives the server's answer.
    // Binding in the destination's family is what makes that draw impossible.
    let limits = crate::limits::Limits::default();
    let config = build_wtransport_client_config(
        &ClientTransportOptions::insecure_loopback(&limits),
        Some("127.0.0.1".parse().expect("v4")),
    )
    .expect("client config");
    let endpoint = wtransport::Endpoint::client(config).expect("endpoint");
    assert!(endpoint.local_addr().expect("local addr").is_ipv4());
}

#[tokio::test]
async fn a_client_endpoint_for_an_unnamed_destination_keeps_the_dual_stack_bind() {
    let limits = crate::limits::Limits::default();
    let config =
        build_wtransport_client_config(&ClientTransportOptions::insecure_loopback(&limits), None)
            .expect("client config");
    let endpoint = wtransport::Endpoint::client(config).expect("endpoint");
    assert!(endpoint.local_addr().expect("local addr").is_ipv6());
    assert!(matches!(
        client_bind_config(None),
        wtransport::config::IpBindConfig::InAddrAnyDual
    ));
}

#[test]
fn a_client_endpoint_for_an_ipv6_destination_keeps_the_dual_stack_bind() {
    assert!(matches!(
        client_bind_config(Some("::1".parse().expect("v6"))),
        wtransport::config::IpBindConfig::InAddrAnyDual
    ));
}

#[test]
fn an_unparsable_connect_url_is_a_malformed_request_not_a_tls_failure() {
    for bad in ["not a url", "", "https://", "https://[::1"] {
        let err = super::connect_url_and_resolver(bad, None).unwrap_err();
        assert!(
            err.starts_with("E_INVALID_ARGUMENT: invalid URL:"),
            "{bad:?} gave {err}"
        );
    }
}

#[test]
fn the_connect_destination_is_named_from_the_resolver_or_an_ip_host_and_not_from_a_name() {
    // The SNI-override shape every cohort connect takes: an IP host plus a
    // serverName, which becomes a StaticSocketResolver aimed at that IP while the
    // connect URL carries the name. The destination is the IP the resolver dials.
    let super::resolver::ConnectTarget {
        connect_url,
        resolver,
        destination_ip: connect_url_ip,
        ..
    } = super::connect_url_and_resolver("https://127.0.0.1:4433/", Some("wt-compare.local"))
        .expect("resolver form");
    assert_eq!(connect_url, "https://wt-compare.local:4433/");
    assert!(matches!(
        resolver,
        Some(super::StaticSocketResolver::Fixed(addr)) if addr == "127.0.0.1:4433".parse().expect("addr")
    ));
    assert_eq!(
        connect_url_ip,
        Some("127.0.0.1".parse::<std::net::IpAddr>().expect("v4"))
    );
    // A bare IP host with no override is still nameable.
    let super::resolver::ConnectTarget {
        destination_ip: plain_url_ip,
        ..
    } = super::connect_url_and_resolver("https://127.0.0.1:4433/", None).expect("plain form");
    assert_eq!(
        plain_url_ip,
        Some("127.0.0.1".parse::<std::net::IpAddr>().expect("v4"))
    );
    // A hostname wtransport resolves itself is not nameable here, and keeps the
    // dual-stack bind rather than guessing a family.
    let super::resolver::ConnectTarget {
        destination_ip: named_url_ip,
        ..
    } = super::connect_url_and_resolver("https://example.invalid:4433/", None).expect("named form");
    assert_eq!(named_url_ip, None);
}

#[test]
fn stream_caps_admit_up_to_the_cap_per_direction_and_release_on_drop() {
    let m = Arc::new(super::ClientMetrics::default());
    assert!(!m.try_admit_stream(crate::client_stream::StreamKind::Bidi, 0));
    assert!(m.try_admit_stream(crate::client_stream::StreamKind::Bidi, 2));
    let held = crate::client_stream::StreamGuard::client(
        Arc::clone(&m),
        crate::client_stream::StreamKind::Bidi,
    );
    assert!(m.try_admit_stream(crate::client_stream::StreamKind::Bidi, 2));
    let second = crate::client_stream::StreamGuard::client(
        Arc::clone(&m),
        crate::client_stream::StreamKind::Bidi,
    );
    assert!(
        !m.try_admit_stream(crate::client_stream::StreamKind::Bidi, 2),
        "third bidi must be refused"
    );
    assert!(
        m.try_admit_stream(crate::client_stream::StreamKind::Uni, 1),
        "uni has its own cap"
    );
    let uni = crate::client_stream::StreamGuard::client(
        Arc::clone(&m),
        crate::client_stream::StreamKind::Uni,
    );
    assert!(!m.try_admit_stream(crate::client_stream::StreamKind::Uni, 1));
    assert_eq!(m.streams_active.load(Ordering::Relaxed), 3);
    drop(held);
    assert_eq!(m.streams_bidi_active.load(Ordering::Relaxed), 1);
    assert!(
        m.try_admit_stream(crate::client_stream::StreamKind::Bidi, 2),
        "a released slot is reusable"
    );
    let replacement = crate::client_stream::StreamGuard::client(
        Arc::clone(&m),
        crate::client_stream::StreamKind::Bidi,
    );
    assert!(
        !m.try_admit_stream(crate::client_stream::StreamKind::Bidi, 0),
        "a zero cap admits nothing"
    );
    assert_eq!(m.streams_bidi_active.load(Ordering::Relaxed), 2);
    assert_eq!(m.streams_uni_active.load(Ordering::Relaxed), 1);
    drop((second, uni, replacement));
    assert_eq!(m.streams_bidi_active.load(Ordering::Relaxed), 0);
    assert_eq!(m.streams_uni_active.load(Ordering::Relaxed), 0);
    assert_eq!(m.streams_active.load(Ordering::Relaxed), 0);
}

#[test]
fn concurrent_admissions_never_exceed_the_cap() {
    let m = Arc::new(super::ClientMetrics::default());
    let admitted: usize = std::thread::scope(|scope| {
        let handles: Vec<_> = (0..16)
            .map(|_| {
                let m = Arc::clone(&m);
                scope.spawn(move || {
                    (0..100)
                        .filter(|_| m.try_admit_stream(crate::client_stream::StreamKind::Bidi, 50))
                        .count()
                })
            })
            .collect();
        handles.into_iter().map(|h| h.join().expect("thread")).sum()
    });
    assert_eq!(admitted, 50);
    assert_eq!(m.streams_bidi_active.load(Ordering::Relaxed), 50);
}

#[tokio::test]
async fn accept_admitted_refuses_streams_over_the_cap_and_keeps_accepting() {
    let m = Arc::new(super::ClientMetrics::default());
    assert!(m.try_admit_stream(crate::client_stream::StreamKind::Uni, 1));
    // The one slot is taken; it frees after the third refusal, as a
    // finishing stream would.
    let held = std::sync::Mutex::new(Some(crate::client_stream::StreamGuard::client(
        Arc::clone(&m),
        crate::client_stream::StreamKind::Uni,
    )));
    let next = std::sync::atomic::AtomicU32::new(0);
    let refused = std::sync::Mutex::new(Vec::new());
    let (stream, _guard) = super::accept_admitted(
        || {
            let n = next.fetch_add(1, Ordering::Relaxed);
            async move { Ok::<u32, ()>(n) }
        },
        |n: u32| {
            let mut refused = refused.lock().unwrap();
            refused.push(n);
            if refused.len() == 3 {
                held.lock().unwrap().take();
            }
        },
        &m,
        crate::client_stream::StreamKind::Uni,
        1,
    )
    .await
    .expect("admitted once the slot frees");
    assert_eq!(*refused.lock().unwrap(), vec![0, 1, 2]);
    assert_eq!(stream, 3);
    assert_eq!(m.streams_uni_active.load(Ordering::Relaxed), 1);
}

#[test]
fn client_quic_concurrency_follows_the_stream_caps() {
    // Smoke: building the transport config with tiny and huge caps must not
    // panic (the VarInt clamp), matching the server's alignment.
    let limits = crate::limits::Limits {
        max_streams_per_session_bidi: 1,
        max_streams_per_session_uni: u64::MAX,
        ..Default::default()
    };
    let config =
        super::build_quic_transport_config(CongestionControlMode::Default, 60_000, 0, &limits);
    let actual = format!("{config:?}");
    assert!(
        actual.contains("max_concurrent_bidi_streams: 17,"),
        "{actual}"
    );
    assert!(
        actual.contains("max_concurrent_uni_streams: 65552,"),
        "{actual}"
    );
}

#[test]
fn a_server_name_override_keeps_dialing_the_url_host() {
    // Bracketed IPv6: `host_str()` is "[::1]", which is not an IpAddr.
    let super::resolver::ConnectTarget {
        connect_url: url,
        destination_ip: url_ip,
        ..
    } = super::connect_url_and_resolver("https://[::1]:4433/wt?x=1", Some("wt.test"))
        .expect("v6 form");
    assert_eq!(url, "https://wt.test:4433/wt?x=1");
    assert_eq!(url_ip, Some("::1".parse::<std::net::IpAddr>().expect("v6")));
    // A hostname: dial the URL host, never the SNI name.
    let super::resolver::ConnectTarget {
        connect_url: url,
        resolver,
        destination_ip: url_ip,
        ..
    } = super::connect_url_and_resolver("https://localhost:4433/", Some("wt.test"))
        .expect("named form");
    assert_eq!(url, "https://wt.test:4433/");
    assert!(matches!(
        resolver,
        Some(super::StaticSocketResolver::Host(ref h)) if h == "localhost:4433"
    ));
    assert_eq!(url_ip, None);
}

#[test]
fn an_unusable_server_name_override_is_an_invalid_argument() {
    let err = super::connect_url_and_resolver("https://localhost:4433/", Some("bad name"))
        .expect_err("a space is not a host");
    assert!(
        err.starts_with("E_INVALID_ARGUMENT: invalid serverName"),
        "{err}"
    );
}

#[test]
fn a_server_name_rustls_refuses_is_an_invalid_argument() {
    let label = "a".repeat(60);
    let long = [label.as_str(); 5].join(".");
    for name in ["a".repeat(300), "a".repeat(64), long] {
        let err = super::connect_url_and_resolver("https://localhost:4433/", Some(&name))
            .expect_err("not a DNS name rustls takes");
        assert!(
            err.starts_with("E_INVALID_ARGUMENT: invalid serverName"),
            "{err}"
        );
    }
}

#[test]
fn a_server_name_that_would_change_the_dial_target_is_an_invalid_argument() {
    // An IP literal (in any spelling the URL parser normalises to one) would
    // become the URL host, which wtransport dials without the resolver; a port
    // would be dropped or dialed. serverName is the SNI only.
    for name in [
        "127.0.0.1",
        "127.0.0.1:1",
        "0x7f.1",
        "2130706433",
        "[::1]",
        "::1",
        "alt.test:1",
        "localhost:443",
        "a.test/x",
    ] {
        let err =
            super::connect_url_and_resolver("https://[::1]:4433/", Some(name)).expect_err(name);
        assert!(
            err.starts_with("E_INVALID_ARGUMENT: invalid serverName"),
            "{name:?} gave {err}"
        );
    }
    for name in [
        "alt.test",
        "localhost",
        "WT.Example",
        "a-b.c",
        "xn--bcher-kva.example",
    ] {
        let super::resolver::ConnectTarget {
            connect_url: url,
            destination_ip: url_ip,
            ..
        } = super::connect_url_and_resolver("https://[::1]:4433/", Some(name)).expect(name);
        assert_eq!(url, format!("https://{}:4433/", name.to_ascii_lowercase()));
        assert_eq!(url_ip, Some("::1".parse::<std::net::IpAddr>().expect("v6")));
    }
    // A Unicode name is sent as its A-label, as before.
    let super::resolver::ConnectTarget {
        connect_url: url, ..
    } = super::connect_url_and_resolver("https://[::1]:4433/", Some("bücher.example"))
        .expect("an IDN name");
    assert_eq!(url, "https://xn--bcher-kva.example:4433/");
}

#[test]
fn a_bracketed_ipv6_url_host_is_nameable_without_an_override() {
    let super::resolver::ConnectTarget {
        destination_ip: url_ip,
        ..
    } = super::connect_url_and_resolver("https://[::1]:4433/", None).expect("v6 form");
    assert_eq!(url_ip, Some("::1".parse::<std::net::IpAddr>().expect("v6")));
}

#[tokio::test]
async fn the_host_resolver_resolves_the_url_host_not_the_name_it_is_asked_for() {
    use wtransport::config::DnsResolver;
    let resolver = super::StaticSocketResolver::Host("localhost:4433".to_string());
    let addr = resolver
        .resolve("wt.invalid:4433")
        .await
        .expect("lookup")
        .expect("an address");
    assert!(addr.ip().is_loopback(), "{addr}");
    assert_eq!(addr.port(), 4433);
}

#[test]
fn platform_root_certs_are_read_once_per_process_and_kept_beside_a_custom_ca() {
    // One Keychain walk per process: both reads hand back the same slice.
    let first = platform_root_certs();
    let second = platform_root_certs();
    assert!(std::ptr::eq(first.as_ptr(), second.as_ptr()));
    let mut accepted = rustls::RootCertStore::empty();
    accepted.add_parsable_certificates(first.iter().cloned());
    let platform = build_root_cert_store(None).expect("platform store");
    assert_eq!(platform.roots, accepted.roots);
    // Parsed once: a second connect without a custom CA shares the store.
    assert!(Arc::ptr_eq(
        &platform,
        &build_root_cert_store(None).expect("platform store")
    ));
    // A custom CA is added beside the platform roots, not instead of them.
    let identity = wtransport::Identity::self_signed(["localhost"]).expect("identity");
    let ca_pem = identity
        .certificate_chain()
        .as_slice()
        .iter()
        .map(wtransport::tls::Certificate::to_pem)
        .collect::<Vec<_>>()
        .join("");
    let with_ca = build_root_cert_store(Some(&ca_pem)).expect("store with a custom CA");
    assert_eq!(with_ca.len(), accepted.len() + 1);
    assert!(with_ca.roots.starts_with(&accepted.roots));
}

#[test]
fn build_root_cert_store_rejects_parseable_but_unaccepted_cert() {
    let pem = "-----BEGIN CERTIFICATE-----\nAQIDBAUGBwgJCgsMDQ4PEA==\n-----END CERTIFICATE-----";
    let err = build_root_cert_store(Some(pem))
        .expect_err("expected parseable but unaccepted cert to fail");
    assert!(err.contains("E_TLS: CA PEM parsed but no certificates were accepted"));
}

#[test]
fn build_root_cert_store_rejects_no_valid_cert_entries() {
    let pem = "-----BEGIN NOT-A-CERT-----\nAQIDBAUGBwgJCgsMDQ4PEA==\n-----END NOT-A-CERT-----";
    let err = build_root_cert_store(Some(pem)).expect_err("expected no valid cert entries");
    assert!(err.contains("E_TLS: no valid CA certificate found in caPem"));
}

#[test]
fn build_root_cert_store_rejects_malformed_cert_pem() {
    let pem = "-----BEGIN CERTIFICATE-----\n!!not-base64!!\n-----END CERTIFICATE-----";
    let err = build_root_cert_store(Some(pem)).expect_err("expected malformed PEM failure");
    assert!(err.contains("E_TLS: invalid CA PEM"));
}

#[test]
fn parse_client_options_rejects_invalid_json() {
    let err = parse_client_options("{").expect_err("expected invalid JSON");
    assert!(err.starts_with("E_INTERNAL:"), "{err}");
    assert!(err.contains("client options JSON"), "{err}");
}

#[test]
fn client_limits_come_from_the_parsed_options_with_the_limits_errors() {
    let limits = parse_client_limits(&json!({ "limits": { "maxDatagramSize": 900 } }))
        .expect("valid limits")
        .limits;
    assert_eq!(limits.max_datagram_size, 900);
    assert_eq!(
        parse_client_limits(&json!({}))
            .expect("defaults")
            .limits
            .max_datagram_size,
        crate::limits::Limits::default().max_datagram_size
    );
    assert_eq!(
        parse_client_limits(&json!({ "limits": 5 }))
            .expect_err("not an object")
            .to_string(),
        "E_INVALID_ARGUMENT: limits must be an object"
    );
    let err = parse_client_limits(&json!({ "limits": { "maxDatagramSize": -1 } }))
        .expect_err("below the floor")
        .to_string();
    assert!(err.starts_with("E_INVALID_ARGUMENT:"), "{err}");
}

/// The connect timeouts keep today's client defaults: handshake 10 s, idle
/// 30 s, keep-alive idle/3 when absent, and an explicit 0 keep-alive is 0.
#[test]
fn client_timeouts_keep_their_defaults_and_an_explicit_zero_keep_alive() {
    for (handshake, handshake_ms) in [(None, 10_000), (Some(2_500), 2_500)] {
        for (idle, idle_ms) in [(None, 30_000), (Some(9_000), 9_000)] {
            for (keep_alive, keep_alive_ms) in [(None, idle_ms / 3), (Some(0), 0), (Some(700), 700)]
            {
                let mut limits = serde_json::Map::new();
                for (key, value) in [
                    ("handshakeTimeoutMs", handshake),
                    ("idleTimeoutMs", idle),
                    ("keepAliveIntervalMs", keep_alive),
                ] {
                    if let Some(value) = value {
                        limits.insert(key.to_string(), json!(value));
                    }
                }
                let case = format!("{handshake:?}/{idle:?}/{keep_alive:?}");
                let opts = if limits.is_empty() {
                    json!({})
                } else {
                    json!({ "limits": limits })
                };
                let t = parse_client_limits(&opts).expect("valid limits").timeouts;
                assert_eq!(
                    (t.handshake_ms, t.idle_ms, t.keep_alive_ms),
                    (handshake_ms, idle_ms, keep_alive_ms),
                    "{case}"
                );
            }
        }
    }
}

/// The pool key holds the parsed congestion controller: an omitted field and
/// "default" share an entry, a different controller does not.
#[test]
fn pooled_connects_share_an_entry_only_with_the_same_congestion_controller() {
    let url = "https://example.test/";
    let key = |congestion: Option<&str>| {
        let mut opts = json!({"allowPooling": true});
        if let Some(mode) = congestion {
            opts["congestionControl"] = json!(mode);
        }
        super::connect::pool_key_for(url, opts)
    };
    assert_eq!(key(None), key(Some("default")));
    assert_ne!(
        key(Some("throughput")),
        key(Some("default")),
        "throughput shared"
    );
    assert_ne!(key(Some("low-latency")), key(None), "low-latency shared");
    assert_ne!(key(Some("throughput")), key(Some("low-latency")));
}

/// The retain knob is process-wide, so this runs alone in a child process:
/// in the shared test process another test's datagram may have filled it.
#[test]
fn connect_resolves_the_retain_knob_before_the_session_moves_off_the_js_thread() {
    if std::env::var_os("WT_TEST_DIAGNOSTIC_CHILD").is_none() {
        let mut command = std::process::Command::new(std::env::current_exe().unwrap());
        command.env("WT_TEST_DIAGNOSTIC_CHILD", "1");
        crate::lib_tests::run_exact_child(
            command,
            std::thread::current().name().unwrap(),
            std::time::Duration::from_secs(15),
        )
        .unwrap_or_else(|reason| panic!("{reason}"));
        return;
    }
    assert!(
        !super::datagrams::retain_knob_resolved(),
        "the child resolved the knob before connect"
    );
    super::connect_napi::parse_connect_request("{}").expect("valid options");
    assert!(
        super::datagrams::retain_knob_resolved(),
        "retain knob unresolved after connect"
    );
}

#[test]
fn parse_congestion_control_maps_supported_values() {
    let throughput = parse_congestion_control(&json!({ "congestionControl": "throughput" }))
        .expect("throughput should parse");
    assert_eq!(throughput, CongestionControlMode::Throughput);
    assert_eq!(congestion_controller_label(throughput), "bbr");

    let low_latency = parse_congestion_control(&json!({ "congestionControl": "low-latency" }))
        .expect("low-latency should parse");
    assert_eq!(low_latency, CongestionControlMode::LowLatency);
    assert_eq!(congestion_controller_label(low_latency), "new_reno");

    let default_mode = parse_congestion_control(&json!({})).expect("default should parse");
    assert_eq!(default_mode, CongestionControlMode::Default);
    assert_eq!(congestion_controller_label(default_mode), "cubic");
}

fn qpack_capacity(opts: serde_json::Value) -> u64 {
    parse_qpack_max_table_capacity(&opts).expect("options should be accepted")
}

#[test]
fn parse_qpack_capacity_defaults_to_static_only() {
    assert_eq!(qpack_capacity(json!({})), 0);
    assert_eq!(qpack_capacity(json!({ "enableDynamicQpack": false })), 0);
}

#[test]
fn parse_qpack_capacity_preset_expands_to_4096() {
    assert_eq!(qpack_capacity(json!({ "enableDynamicQpack": true })), 4096);
}

#[test]
fn parse_qpack_capacity_explicit_wins_over_preset() {
    // Explicit capacity beats the boolean preset in both directions.
    assert_eq!(
        qpack_capacity(json!({ "qpackMaxTableCapacity": 1024, "enableDynamicQpack": true })),
        1024
    );
    assert_eq!(
        qpack_capacity(json!({ "qpackMaxTableCapacity": 0, "enableDynamicQpack": true })),
        0
    );
}

#[test]
fn parse_qpack_capacity_clamps_to_max() {
    assert_eq!(
        qpack_capacity(json!({ "qpackMaxTableCapacity": 1_000_000 })),
        65536
    );
}

/// A capacity that is present but unusable is rejected, rather than falling
/// through to a preset the caller never asked for.
#[test]
fn parse_qpack_capacity_rejects_a_value_that_is_not_a_count() {
    for value in [json!(-1), json!(1.5), json!("4096"), json!(true), json!([])] {
        let error = parse_qpack_max_table_capacity(
            &json!({ "qpackMaxTableCapacity": value, "enableDynamicQpack": true }),
        )
        .expect_err("a non-integer capacity should be rejected")
        .to_string();

        assert!(
            error.starts_with("E_INVALID_ARGUMENT: qpackMaxTableCapacity"),
            "unexpected error: {error}"
        );
    }

    // An explicit null is absence, not a malformed value.
    assert_eq!(
        qpack_capacity(json!({ "qpackMaxTableCapacity": null, "enableDynamicQpack": true })),
        4096
    );
}

async fn failed_callback_close(status: napi::Status) -> (u32, String) {
    let handle_id = format!("delivery-failure-client-{status:?}");
    let (dgram_send_tx, _dgram_send_rx) = mpsc::channel::<Vec<u8>>(1);
    let (_dgram_recv_tx, dgram_recv_rx) = mpsc::channel::<bytes::Bytes>(1);
    let (open_bi_tx, _open_bi_rx) = mpsc::channel(1);
    let (open_uni_tx, _open_uni_rx) = mpsc::channel(1);
    let (accept_bi_tx, _accept_bi_rx) = mpsc::channel(1);
    let (accept_uni_tx, _accept_uni_rx) = mpsc::channel(1);
    let (close_tx, mut close_rx) = watch::channel((0u32, String::new()));
    let closed_flag = Arc::new(AtomicBool::new(false));
    let handle = ClientSessionHandle {
        id: handle_id.clone(),
        peer_ip: "127.0.0.1".to_string(),
        peer_port: 4433,
        dgram_send_tx,
        dgram_recv_rx: Arc::new(TokioMutex::new(dgram_recv_rx)),
        datagram_budget_bytes: 1024,
        backpressure_timeout_ms: 50,
        max_datagram_size: 1200,
        stream_open_bi_tx: open_bi_tx,
        stream_open_uni_tx: open_uni_tx,
        stream_accept_bi_tx: accept_bi_tx,
        stream_accept_uni_tx: accept_uni_tx,
        close_tx: Arc::new(close_tx),
        client_metrics: Arc::new(ClientMetrics::default()),
        closed: Arc::clone(&closed_flag),
        datagram_lifecycle_notify: Arc::new(Notify::new()),
        transport: Arc::default(),
        send_line: Arc::default(),
        zero_rtt: None,
    };
    let insertion = insert_registry_entry(&CLIENT_HANDLE_REGISTRY, handle);
    assert!(!insertion.poison_recovered);

    handle_connect_callback_status(Some(&handle_id), status);

    assert!(closed_flag.load(Ordering::Relaxed));
    assert!(
        CLIENT_HANDLE_REGISTRY
            .lock()
            .expect("registry lock")
            .get(&handle_id)
            .is_none()
    );
    timeout(BOUND, close_rx.changed())
        .await
        .expect("close signal deadline")
        .expect("close signal");
    close_rx.borrow().clone()
}

#[tokio::test(flavor = "current_thread")]
async fn delivery_failure_removes_registry_entry_and_signals_close() {
    let (code, reason) = failed_callback_close(napi::Status::Closing).await;
    // The environment is going away, as on the cleanup-hook path: a quiet
    // close, not an internal error sent to the peer.
    assert_eq!((code, reason.as_str()), (0, ""));
}

#[tokio::test(flavor = "current_thread")]
async fn a_connect_callback_that_fails_for_another_reason_closes_with_e_internal() {
    let (code, reason) = failed_callback_close(napi::Status::QueueFull).await;
    assert_eq!(code, 0);
    assert!(reason.starts_with("E_INTERNAL:"), "{reason}");
    assert!(reason.contains("connect callback"), "{reason}");
    assert!(reason.contains("QueueFull"), "{reason}");
}

#[test]
fn remove_registry_entry_recovers_poison_and_removes_entry() {
    let local_registry = Mutex::new(HashMap::<String, ClientSessionHandle>::new());
    let handle_id = "poisoned-entry".to_string();
    let (dgram_send_tx, _dgram_send_rx) = mpsc::channel::<Vec<u8>>(1);
    let (_dgram_recv_tx, dgram_recv_rx) = mpsc::channel::<bytes::Bytes>(1);
    let (open_bi_tx, _open_bi_rx) = mpsc::channel(1);
    let (open_uni_tx, _open_uni_rx) = mpsc::channel(1);
    let (accept_bi_tx, _accept_bi_rx) = mpsc::channel(1);
    let (accept_uni_tx, _accept_uni_rx) = mpsc::channel(1);
    let (close_tx, _close_rx) = watch::channel((0u32, String::new()));
    local_registry.lock().expect("seed local registry").insert(
        handle_id.clone(),
        ClientSessionHandle {
            id: handle_id.clone(),
            peer_ip: "127.0.0.1".to_string(),
            peer_port: 4433,
            dgram_send_tx,
            dgram_recv_rx: Arc::new(TokioMutex::new(dgram_recv_rx)),
            datagram_budget_bytes: 1024,
            backpressure_timeout_ms: 50,
            max_datagram_size: 1200,
            stream_open_bi_tx: open_bi_tx,
            stream_open_uni_tx: open_uni_tx,
            stream_accept_bi_tx: accept_bi_tx,
            stream_accept_uni_tx: accept_uni_tx,
            close_tx: Arc::new(close_tx),
            client_metrics: Arc::new(ClientMetrics::default()),
            closed: Arc::new(AtomicBool::new(false)),
            datagram_lifecycle_notify: Arc::new(Notify::new()),
            transport: Arc::default(),
            send_line: Arc::default(),
            zero_rtt: None,
        },
    );
    let _ = std::panic::catch_unwind(|| {
        let _guard = local_registry.lock().expect("lock local registry");
        panic!("poison local registry");
    });

    let removal = remove_registry_entry(&local_registry, &handle_id);
    assert!(removal.poison_recovered);
    assert!(removal.value.is_some());
    let remaining = local_registry
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    assert!(remaining.get(&handle_id).is_none());
}

// --- batch datagram read -------------------------------------------

#[test]
fn batch_max_is_clamped_into_range_silently() {
    assert_eq!(clamp_client_batch_max(0), 1);
    assert_eq!(clamp_client_batch_max(1), 1);
    assert_eq!(clamp_client_batch_max(64), 64);
    assert_eq!(clamp_client_batch_max(DATAGRAM_BATCH_MAX), 256);
    assert_eq!(clamp_client_batch_max(DATAGRAM_BATCH_MAX + 1), 256);
    assert_eq!(clamp_client_batch_max(u32::MAX), 256);
}

#[tokio::test(flavor = "current_thread")]
async fn a_batch_drains_in_order_up_to_its_cap_and_leaves_the_rest_queued() {
    let h = DatagramTestHarness::new("batch-order", 16, 1 << 20);
    for tag in 0..6u8 {
        h.charge_and_enqueue(payload(tag));
    }

    let batch = timeout(BOUND, h.read_state().read_batch(4))
        .await
        .expect("batch read is bounded")
        .expect("a queued batch");
    assert_eq!(batch.len(), 4, "the cap is exact");
    for (index, item) in batch.iter().enumerate() {
        assert_eq!(item, &payload(index as u8), "batches keep queue order");
    }
    // Exactly the drained items were refunded, and only those.
    assert_eq!(h.queued_bytes(), 2 * PAYLOAD as u64);

    let rest = timeout(BOUND, h.read_state().read_batch(32))
        .await
        .expect("bounded")
        .expect("the remainder");
    assert_eq!(rest, vec![payload(4), payload(5)]);
    assert_eq!(h.queued_bytes(), 0);
}

// A scheduler yield alone cannot prove the read was ever polled. Keep
// the same task and waker across enqueue and close to exercise wake-ups.
async fn park_read<F>(read: F) -> tokio::task::JoinHandle<F::Output>
where
    F: std::future::Future + Send + 'static,
    F::Output: Send + 'static,
{
    let (observed, pending) = tokio::sync::oneshot::channel();
    let task = tokio::spawn(async move {
        tokio::pin!(read);
        let mut observed = Some(observed);
        std::future::poll_fn(|cx| {
            let state = read.as_mut().poll(cx);
            if let Some(tx) = observed.take() {
                tx.send(state.is_pending()).expect("receiver");
            }
            state
        })
        .await
    });
    assert!(
        timeout(BOUND, pending)
            .await
            .expect("first poll")
            .expect("read task")
    );
    task
}

/// A batch never resolves empty: with nothing queued it parks for the first
/// item and returns it alone.
#[tokio::test(flavor = "current_thread")]
async fn a_batch_parks_for_its_first_item_and_never_resolves_empty() {
    let h = DatagramTestHarness::new("batch-first-item", 8, 1 << 20);
    let state = h.read_state();
    let parked = park_read(async move { state.read_batch(16).await }).await;

    tokio::task::yield_now().await;
    assert!(
        !parked.is_finished(),
        "an empty queue must park, not return"
    );

    h.charge_and_enqueue(payload(7));
    let batch = timeout(BOUND, parked)
        .await
        .expect("bounded")
        .expect("join")
        .expect("one item");
    assert_eq!(batch, vec![payload(7)]);
    assert_eq!(h.queued_bytes(), 0);
}

/// Partial-then-EOF: the queued remainder is delivered as a short batch,
/// and only the next call reports EOF.
#[tokio::test(flavor = "current_thread")]
async fn a_partial_batch_precedes_eof_when_every_sender_is_gone() {
    let mut h = DatagramTestHarness::new("batch-partial-eof", 8, 1 << 20);
    h.charge_and_enqueue(payload(1));
    h.charge_and_enqueue(payload(2));
    h.close_senders();

    let batch = timeout(BOUND, h.read_state().read_batch(64))
        .await
        .expect("bounded")
        .expect("the queued remainder arrives before EOF");
    assert_eq!(batch, vec![payload(1), payload(2)]);
    assert_eq!(h.queued_bytes(), 0);

    // Only the next call reports EOF.
    assert!(
        timeout(BOUND, h.read_state().read_batch(64))
            .await
            .expect("bounded")
            .is_none()
    );
}

#[tokio::test(flavor = "current_thread")]
async fn eof_with_no_items_resolves_null_on_both_lanes() {
    for lane in ["batch", "single"] {
        let mut h = DatagramTestHarness::new("batch-eof", 8, 1 << 20);
        h.close_senders();
        let empty = match lane {
            "batch" => timeout(BOUND, h.read_state().read_batch(8))
                .await
                .expect("bounded")
                .is_none(),
            _ => timeout(BOUND, h.read_state().read_one())
                .await
                .expect("bounded")
                .is_none(),
        };
        assert!(empty, "{lane}: EOF with nothing queued resolves null");
    }
}

/// One decrement per drained item, never per call and never per byte twice.
#[tokio::test(flavor = "current_thread")]
async fn each_drained_item_decrements_queued_bytes_exactly_once() {
    let h = DatagramTestHarness::new("batch-accounting", 64, 1 << 20);
    for tag in 0..10u8 {
        h.charge_and_enqueue(payload(tag));
    }
    assert_eq!(h.queued_bytes(), 10 * PAYLOAD as u64);

    let batch = timeout(BOUND, h.read_state().read_batch(10))
        .await
        .expect("bounded")
        .expect("ten items");
    assert_eq!(batch.len(), 10);
    assert_eq!(h.queued_bytes(), 0);

    // A second read on an empty-but-open queue parks; it must not refund.
    let state = h.read_state();
    let parked = park_read(async move { state.read_batch(4).await }).await;
    tokio::task::yield_now().await;
    assert_eq!(h.queued_bytes(), 0);
    mark_client_closed_and_notify(&h.closed, &h.lifecycle_notify);
    assert!(
        timeout(BOUND, parked)
            .await
            .expect("bounded")
            .expect("join")
            .is_none()
    );
    assert_eq!(h.queued_bytes(), 0);
}

/// Capacity conservation at the real channel size: a held batch releases
/// exactly its own slots back, and byte accounting covers only what is
/// actually queued natively.
#[tokio::test(flavor = "current_thread")]
async fn a_held_batch_releases_exactly_its_own_slots() {
    let budget = (CLIENT_DATAGRAM_RECV_CAPACITY as u64 + 512) * PAYLOAD as u64;
    let h = DatagramTestHarness::new("batch-capacity", CLIENT_DATAGRAM_RECV_CAPACITY, budget);
    for _ in 0..CLIENT_DATAGRAM_RECV_CAPACITY {
        h.charge_and_enqueue(payload(1));
    }
    assert!(
        matches!(
            h.sender().try_send(payload(2)),
            Err(mpsc::error::TrySendError::Full(_))
        ),
        "the channel is full at its named capacity"
    );

    let batch_len = 64usize;
    let held = timeout(BOUND, h.read_state().read_batch(batch_len as u32))
        .await
        .expect("bounded")
        .expect("a full batch");
    assert_eq!(held.len(), batch_len);

    for _ in 0..batch_len {
        h.charge_and_enqueue(payload(3));
    }
    assert!(
        matches!(
            h.sender().try_send(payload(4)),
            Err(mpsc::error::TrySendError::Full(_))
        ),
        "a held batch releases its own slots and not one more"
    );

    let native_queued = h.rx.try_lock().unwrap().len();
    assert_eq!(
        native_queued + held.len(),
        CLIENT_DATAGRAM_RECV_CAPACITY + batch_len,
        "native-plus-held items"
    );
    assert_eq!(
        h.queued_bytes(),
        (native_queued * PAYLOAD) as u64,
        "reservation covers the refilled native queue only, not the held batch"
    );
}

// --- close semantics: drop-not-drain, both lanes, both origins ------

/// Documented deviation 3: a close discards what is still queued instead of
/// draining it first, on both lanes and from both close origins — and the
/// bytes those discarded datagrams reserved come back.
#[tokio::test(flavor = "current_thread")]
async fn a_close_drops_queued_datagrams_instead_of_draining_them() {
    for lane in ["batch", "single"] {
        for origin in ["local", "terminal"] {
            let h = DatagramTestHarness::new("batch-drop-not-drain", 16, 1 << 20);
            let state = h.read_state();
            let parked = park_read(async move {
                match lane {
                    "batch" => state.read_batch(8).await,
                    _ => state.read_one().await.map(|one| vec![one]),
                }
            })
            .await;
            tokio::task::yield_now().await;
            assert!(
                !parked.is_finished(),
                "{lane}/{origin}: read must be parked"
            );

            // Queue three datagrams and close without letting the reader
            // run in between, so the biased select — not scheduling luck —
            // decides the outcome.
            for tag in 0..3u8 {
                h.charge_and_enqueue(payload(tag));
            }
            assert_eq!(h.queued_bytes(), 3 * PAYLOAD as u64);
            match origin {
                "local" => h.handle.initiate_close(0, "test".to_string()),
                _ => mark_client_closed_and_notify(&h.closed, &h.lifecycle_notify),
            }

            let result = timeout(BOUND, parked)
                .await
                .unwrap_or_else(|_| panic!("{lane}/{origin}: close must wake the read"))
                .expect("join");
            assert!(
                result.is_none(),
                "{lane}/{origin}: a closed session reports EOF, it does not drain"
            );
            h.assert_queued_bytes_settles_to(0).await;
        }
    }
}

/// A read entered after the close reports EOF straight away and settles the
/// bytes of whatever the close left behind.
#[tokio::test(flavor = "current_thread")]
async fn a_read_entered_after_a_close_reports_eof_and_settles_the_remainder() {
    let h = DatagramTestHarness::new("batch-post-close-read", 16, 1 << 20);
    for tag in 0..4u8 {
        h.charge_and_enqueue(payload(tag));
    }
    h.handle.initiate_close(0, "test".to_string());

    assert!(
        timeout(BOUND, h.read_state().read_batch(8))
            .await
            .expect("bounded")
            .is_none()
    );
    h.assert_queued_bytes_settles_to(0).await;
}

// --- teardown accounting -------------------------------------------

/// The terminal sequence settles the queue when no reader is attached and
/// none ever re-enters, and it fires the close callback along the way.
#[tokio::test(flavor = "current_thread")]
async fn the_terminal_sequence_settles_a_queue_no_reader_will_ever_take() {
    let h = DatagramTestHarness::new("batch-terminal-drain", 16, 1 << 20);
    for tag in 0..5u8 {
        h.charge_and_enqueue(payload(tag));
    }
    let (done_guard, forwarder_exited) = ForwarderDoneGuard::new();
    drop(done_guard); // stand-in for a forwarder that has already exited

    let closed_callback = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&closed_callback);
    timeout(
        TEARDOWN_BOUND,
        settle_client_receive_accounting_after_close(
            &h.rx,
            &h.metrics,
            &h.closed,
            &h.lifecycle_notify,
            forwarder_exited,
            move || flag.store(true, Ordering::Relaxed),
        ),
    )
    .await
    .expect("teardown is bounded");

    assert!(
        closed_callback.load(Ordering::Relaxed),
        "close callback fired"
    );
    assert!(h.closed.load(Ordering::Acquire));
    assert_eq!(h.queued_bytes(), 0);
}

/// A forwarder that never signals must not wedge teardown: the bounded wait
/// expires, the final drain still runs, and the callback already fired.
#[tokio::test(flavor = "current_thread")]
async fn a_forwarder_that_never_signals_cannot_wedge_teardown() {
    if std::env::var_os("WT_TEST_DIAGNOSTIC_CHILD").is_none() {
        let stderr = crate::lib_tests::diagnostic_child(false);
        assert_eq!(
            stderr
                .matches("client receive forwarder did not signal exit within")
                .count(),
            1,
            "{stderr}"
        );
        return;
    }
    let h = DatagramTestHarness::new("batch-terminal-timeout", 16, 1 << 20);
    h.charge_and_enqueue(payload(1));
    // Held for the whole test: this stands in for a forwarder that panicked
    // in a way that never runs its guard, so the wait can only expire.
    let (done_guard, forwarder_exited) = ForwarderDoneGuard::new();

    let closed_callback = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&closed_callback);
    let started = tokio::time::Instant::now();
    timeout(
        TEARDOWN_BOUND,
        settle_client_receive_accounting_after_close(
            &h.rx,
            &h.metrics,
            &h.closed,
            &h.lifecycle_notify,
            forwarder_exited,
            move || flag.store(true, Ordering::Relaxed),
        ),
    )
    .await
    .expect("the wait is bounded, not indefinite");
    assert!(
        started.elapsed() >= super::FORWARDER_EXIT_WAIT,
        "the wait really did run to its bound"
    );
    drop(done_guard);

    assert!(closed_callback.load(Ordering::Relaxed));
    assert_eq!(h.queued_bytes(), 0);
}

async fn wire_item(item: Option<bytes::Bytes>) -> Option<bytes::Bytes> {
    match item {
        Some(bytes) => Some(bytes),
        None => std::future::pending().await,
    }
}

/// A capacity-sized FIFO plus eight refusals. The next receive signals
/// completion of every preceding handoff and remains pending until close.
fn saturated_source(
    capacity: usize,
) -> (
    impl FnMut() -> Option<bytes::Bytes>,
    tokio::sync::oneshot::Receiver<()>,
) {
    let (tx, rx) = tokio::sync::oneshot::channel();
    let mut tx = Some(tx);
    let mut index = 0;
    (
        move || {
            if index < capacity + 8 {
                let item = payload(index as u8);
                index += 1;
                Some(item)
            } else {
                tx.take().unwrap().send(()).unwrap();
                None
            }
        },
        rx,
    )
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn close_with_a_full_client_queue_and_no_reader_settles() {
    let capacity = CLIENT_DATAGRAM_RECV_CAPACITY;
    let budget = (capacity as u64 + 1024) * PAYLOAD as u64;
    let h = DatagramTestHarness::new("batch-full-channel-close", capacity, budget);
    let (mut source, saturated) = saturated_source(capacity);
    let (done_guard, forwarder_exited) = ForwarderDoneGuard::new();
    let forwarder = {
        let tx = h.sender().clone();
        let rx = Arc::clone(&h.rx);
        let metrics = Arc::clone(&h.metrics);
        let closed = Arc::clone(&h.closed);
        let notify = Arc::clone(&h.lifecycle_notify);
        tokio::spawn(async move {
            let _done = done_guard;
            run_client_datagram_forwarder(
                move || wire_item(source()),
                tx,
                rx,
                metrics,
                budget,
                closed,
                notify,
            )
            .await;
        })
    };

    timeout(TEARDOWN_BOUND, saturated)
        .await
        .expect("source stalled")
        .unwrap();
    assert_eq!(h.queued_bytes(), capacity as u64 * PAYLOAD as u64);
    assert_eq!(
        h.metrics.datagrams_in.load(Ordering::Relaxed),
        capacity as u64
    );
    assert_eq!(
        h.metrics.datagrams_dropped.load(Ordering::Relaxed),
        8,
        "eight refused arrivals"
    );

    let closed_callback = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&closed_callback);
    timeout(
        TEARDOWN_BOUND,
        settle_client_receive_accounting_after_close(
            &h.rx,
            &h.metrics,
            &h.closed,
            &h.lifecycle_notify,
            forwarder_exited,
            move || flag.store(true, Ordering::Relaxed),
        ),
    )
    .await
    .expect("teardown must wake the saturated forwarder");

    timeout(TEARDOWN_BOUND, forwarder)
        .await
        .expect("the forwarder exits after the close")
        .expect("forwarder task");
    assert!(closed_callback.load(Ordering::Relaxed));
    h.assert_queued_bytes_settles_to(0).await;
}

/// Own every task through terminal cleanup, including assertion failures
/// inside a task. A timeout is retained even when abort cleanup succeeds.
async fn join_close_test_tasks(
    tasks: &mut tokio::task::JoinSet<(&'static str, usize)>,
) -> Result<Vec<(&'static str, usize)>, String> {
    let mut results = Vec::new();
    let mut failures = Vec::new();
    let joined = timeout(TEARDOWN_BOUND, async {
        while let Some(result) = tasks.join_next().await {
            match result {
                Ok(value) => results.push(value),
                Err(error) => failures.push(error.to_string()),
            }
        }
    })
    .await;
    if joined.is_err() {
        failures.push("close test tasks did not finish within the bound".into());
        tasks.abort_all();
        let cleanup = timeout(TEARDOWN_BOUND, async {
            while let Some(result) = tasks.join_next().await {
                if let Err(error) = result
                    && !error.is_cancelled()
                {
                    failures.push(error.to_string());
                }
            }
        })
        .await;
        if cleanup.is_err() {
            failures.push("aborted close test tasks did not join".into());
        }
    }
    if failures.is_empty() {
        Ok(results)
    } else {
        Err(failures.join("; "))
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn queued_ingress_does_not_acknowledge_a_delayed_reader() {
    let h = DatagramTestHarness::new("delayed-reader-close", 256, 1 << 22);
    let (wire_tx, wire_rx) = mpsc::channel(64);
    for tag in 0..64 {
        wire_tx.try_send(payload(tag)).expect("wire slot");
    }
    drop(wire_tx);
    let wire = Arc::new(TokioMutex::new(wire_rx));
    let (done_guard, forwarder_exited) = ForwarderDoneGuard::new();
    let mut tasks = tokio::task::JoinSet::new();
    let tx = h.sender().clone();
    let rx = Arc::clone(&h.rx);
    let metrics = Arc::clone(&h.metrics);
    let closed = Arc::clone(&h.closed);
    let notify = Arc::clone(&h.lifecycle_notify);
    tasks.spawn(async move {
        let _done = done_guard;
        let source = &wire;
        run_client_datagram_forwarder(
            move || async move { source.lock().await.recv().await },
            tx,
            rx,
            metrics,
            1 << 22,
            closed,
            notify,
        )
        .await;
        ("forwarder", 0)
    });
    let (release_reader, reader_gate) = tokio::sync::oneshot::channel();
    let (ack, mut acknowledged) = tokio::sync::oneshot::channel();
    let state = h.read_state();
    tasks.spawn(async move {
        timeout(TEARDOWN_BOUND, reader_gate)
            .await
            .expect("reader gate deadline")
            .expect("reader gate sender");
        let batch = timeout(TEARDOWN_BOUND, state.read_batch(32))
            .await
            .expect("reader EOF deadline");
        let delivered = batch.map_or(0, |items| {
            assert!(!items.is_empty(), "EOF must be None");
            items.len()
        });
        if delivered > 0 {
            let _ = ack.send(delivered);
        }
        ("reader", delivered)
    });

    let enqueued = timeout(TEARDOWN_BOUND, async {
        while h.metrics.datagrams_in.load(Ordering::Relaxed) < 64 {
            tokio::task::yield_now().await;
        }
    })
    .await;
    let not_acknowledged = matches!(
        acknowledged.try_recv(),
        Err(tokio::sync::oneshot::error::TryRecvError::Empty)
    );
    let callback = AtomicBool::new(false);
    let settled = timeout(
        TEARDOWN_BOUND,
        settle_client_receive_accounting_after_close(
            &h.rx,
            &h.metrics,
            &h.closed,
            &h.lifecycle_notify,
            forwarder_exited,
            || callback.store(true, Ordering::Relaxed),
        ),
    )
    .await;
    let released = release_reader.send(());
    let results = join_close_test_tasks(&mut tasks).await;

    // Assert only after releasing the gate and joining all owned tasks.
    enqueued.expect("64 items reached the queue");
    assert!(
        not_acknowledged,
        "enqueue must not acknowledge a held reader"
    );
    settled.expect("close must settle with the reader held outside its lock");
    released.expect("reader gate must remain live through close");
    let results = results.expect("all test tasks joined cleanly");
    assert!(callback.load(Ordering::Relaxed));
    h.assert_queued_bytes_settles_to(0).await;
    let delivered = results
        .iter()
        .find(|(role, _)| *role == "reader")
        .expect("reader result")
        .1;
    assert_eq!(
        delivered, 0,
        "close discards queued ingress before reader delivery"
    );
}

/// The same teardown while the forwarder is actively delivering onto a
/// non-full channel with a reader parked on it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_close_while_the_forwarder_is_actively_delivering_settles_cleanly() {
    let h = DatagramTestHarness::new("batch-active-close", CLIENT_DATAGRAM_RECV_CAPACITY, 1 << 22);
    let (wire_tx, wire_rx) = mpsc::channel::<bytes::Bytes>(8);
    let wire = Arc::new(TokioMutex::new(wire_rx));

    let (done_guard, forwarder_exited) = ForwarderDoneGuard::new();
    let mut tasks = tokio::task::JoinSet::new();
    let deadline = tokio::time::Instant::now() + TEARDOWN_BOUND;
    let forwarder = {
        let tx = h.sender().clone();
        let rx = Arc::clone(&h.rx);
        let metrics = Arc::clone(&h.metrics);
        let closed = Arc::clone(&h.closed);
        let notify = Arc::clone(&h.lifecycle_notify);
        let wire = Arc::clone(&wire);
        tasks.spawn(async move {
            let _done = done_guard;
            let source = &wire;
            run_client_datagram_forwarder(
                move || async move { source.lock().await.recv().await },
                tx,
                rx,
                metrics,
                1 << 22,
                closed,
                notify,
            )
            .await;
            ("forwarder", 0)
        })
    };

    let feeder_closed = Arc::clone(&h.closed);
    let feeder_notify = Arc::clone(&h.lifecycle_notify);
    let feeder = tasks.spawn(async move {
        let mut sent = 0usize;
        loop {
            let notified = feeder_notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if feeder_closed.load(Ordering::Acquire) {
                break;
            }
            // Close interrupts even a send parked on the full mock wire.
            let result = tokio::select! {
                biased;
                _ = notified => continue,
                result = tokio::time::timeout_at(deadline, wire_tx.send(payload(sent as u8))) => result,
            };
            match result {
                Ok(Ok(())) => sent += 1,
                Ok(Err(_)) if feeder_closed.load(Ordering::Acquire) => break,
                Ok(Err(_)) => panic!("wire disconnected before close"),
                Err(_) => panic!("active feeder exceeded its absolute deadline"),
            }
        }
        ("feeder", sent)
    });

    let (acknowledge, acknowledged) = tokio::sync::oneshot::channel();
    {
        let state = h.read_state();
        tasks.spawn(async move {
            let mut seen = 0usize;
            let mut acknowledge = Some(acknowledge);
            while let Some(batch) = tokio::time::timeout_at(deadline, state.read_batch(32))
                .await
                .expect("active reader exceeded its absolute deadline")
            {
                assert!(!batch.is_empty(), "read_batch must deliver data or EOF");
                seen += batch.len();
                if let Some(acknowledge) = acknowledge.take() {
                    let _ = acknowledge.send(seen);
                }
            }
            ("reader", seen)
        });
    }

    // Only the reader can establish that real delivery has begun. The
    // source cannot naturally exhaust before we initiate close.
    let first_delivery = tokio::time::timeout_at(deadline, acknowledged).await;
    let source_live = !feeder.is_finished() && !forwarder.is_finished();

    let closed_callback = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&closed_callback);
    let settled = timeout(
        TEARDOWN_BOUND,
        settle_client_receive_accounting_after_close(
            &h.rx,
            &h.metrics,
            &h.closed,
            &h.lifecycle_notify,
            forwarder_exited,
            move || flag.store(true, Ordering::Relaxed),
        ),
    )
    .await;
    let results = join_close_test_tasks(&mut tasks).await;

    // All owned tasks have been joined (or aborted and joined on timeout)
    // before any parent assertion, including a missing acknowledgement.
    let first_delivery = first_delivery
        .expect("reader acknowledgement deadline")
        .expect("reader must acknowledge a nonempty batch");
    assert!(first_delivery > 0);
    assert!(
        source_live,
        "feeder and forwarder must remain live until close"
    );
    settled.expect("teardown is bounded while delivery is in flight");
    let results = results.expect("forwarder, feeder and reader settle cleanly");
    let delivered = results
        .iter()
        .find(|(role, _)| *role == "reader")
        .expect("reader EOF result")
        .1;
    assert!(delivered > 0, "the test must observe real delivery");
    assert!(closed_callback.load(Ordering::Relaxed));
    h.assert_queued_bytes_settles_to(0).await;
}

/// Without a terminal drain, only the forwarder's exit releases the queue.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_forwarder_refunds_everything_it_charged_on_its_own_exit() {
    let h = DatagramTestHarness::new("batch-forwarder-refund", 4, 1 << 20);
    let (mut source, saturated) = saturated_source(4);
    let tx = h.sender().clone();
    let rx = Arc::clone(&h.rx);
    let metrics = Arc::clone(&h.metrics);
    let closed = Arc::clone(&h.closed);
    let notify = Arc::clone(&h.lifecycle_notify);
    let forwarder = tokio::spawn(async move {
        run_client_datagram_forwarder(
            move || wire_item(source()),
            tx,
            rx,
            metrics,
            1 << 20,
            closed,
            notify,
        )
        .await;
    });

    timeout(TEARDOWN_BOUND, saturated)
        .await
        .expect("source stalled")
        .unwrap();
    assert_eq!(h.queued_bytes(), 4 * PAYLOAD as u64);
    assert_eq!(h.metrics.datagrams_dropped.load(Ordering::Relaxed), 8);
    mark_client_closed_and_notify(&h.closed, &h.lifecycle_notify);

    timeout(TEARDOWN_BOUND, forwarder)
        .await
        .expect("the forwarder exits on close")
        .expect("forwarder task");
    assert_eq!(
        h.queued_bytes(),
        0,
        "the forwarder's own drain settles the queue"
    );
}

/// A clean end of connection is not a close. When the forwarder runs its
/// source to exhaustion with datagrams still queued and the sticky flag
/// still false, a reader is entitled to every one of them: the forwarder's
/// exit must not drain them away. Only the disconnect-driven EOF follows.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_clean_connection_end_delivers_the_remainder_instead_of_discarding_it() {
    let mut h = DatagramTestHarness::new("batch-clean-eof", CLIENT_DATAGRAM_RECV_CAPACITY, 1 << 20);
    let queued = 40usize;
    let wire = Arc::new(TokioMutex::new({
        let (wire_tx, wire_rx) = mpsc::channel::<bytes::Bytes>(queued);
        for tag in 0..queued {
            wire_tx.try_send(payload(tag as u8)).expect("wire slot");
        }
        // Dropping the wire sender is what makes the source run dry, which
        // is how a cleanly ended connection reaches the forwarder.
        drop(wire_tx);
        wire_rx
    }));

    let tx = h.sender().clone();
    let rx = Arc::clone(&h.rx);
    let metrics = Arc::clone(&h.metrics);
    let closed = Arc::clone(&h.closed);
    let notify = Arc::clone(&h.lifecycle_notify);
    let forwarder = tokio::spawn(async move {
        let source = &wire;
        run_client_datagram_forwarder(
            move || async move { source.lock().await.recv().await },
            tx,
            rx,
            metrics,
            1 << 20,
            closed,
            notify,
        )
        .await;
    });
    timeout(TEARDOWN_BOUND, forwarder)
        .await
        .expect("the forwarder finishes when its source runs dry")
        .expect("forwarder task");

    // No close happened, so nothing may have been discarded.
    assert!(!h.closed.load(Ordering::Acquire), "this is not a close");
    h.close_senders();

    let mut delivered = Vec::new();
    while let Some(batch) = timeout(TEARDOWN_BOUND, h.read_state().read_batch(16))
        .await
        .expect("bounded")
    {
        delivered.extend(batch);
    }
    assert_eq!(
        delivered.len(),
        queued,
        "every datagram the forwarder accepted must still be deliverable"
    );
    for (index, item) in delivered.iter().enumerate() {
        assert_eq!(item, &payload(index as u8), "and in order");
    }
    assert_eq!(h.queued_bytes(), 0, "and their bytes settle on delivery");
}

/// A oneshot, not a notify: the guard fires even if the waiter registers
/// after the forwarder has already finished, so there is no lost wake.
#[tokio::test(flavor = "current_thread")]
async fn the_forwarder_done_signal_cannot_be_lost() {
    let (guard, exited) = ForwarderDoneGuard::new();
    drop(guard);
    assert!(timeout(BOUND, exited).await.expect("bounded").is_ok());
}

/// The signal fires on panic unwind too, which is what makes the bounded
/// wait panic insurance rather than a hang.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_forwarder_done_signal_fires_on_panic_unwind() {
    let (guard, exited) = ForwarderDoneGuard::new();
    let panicked = tokio::spawn(async move {
        let _guard = guard;
        panic!("forwarder body panicked");
    });
    assert!(timeout(BOUND, exited).await.expect("bounded").is_ok());
    assert!(panicked.await.expect_err("panic expected").is_panic());
}

/// The napi read lanes both go through one routine, so `read_one` is the
/// max=1 extraction over `read_batch` and shares its close path.
#[tokio::test(flavor = "current_thread")]
async fn the_single_read_lane_is_the_max_one_extraction() {
    let h = DatagramTestHarness::new("batch-single-lane", 8, 1 << 20);
    h.charge_and_enqueue(payload(1));
    h.charge_and_enqueue(payload(2));

    let one = timeout(BOUND, h.read_state().read_one())
        .await
        .expect("bounded")
        .expect("one item");
    assert_eq!(one, payload(1));
    assert_eq!(
        h.queued_bytes(),
        PAYLOAD as u64,
        "the single lane takes exactly one item's bytes"
    );
}

/// Binds a loopback client endpoint, connects it to a fresh server, and
/// returns the connection with the client's local port and the server side.
pub(super) async fn loopback_client_connection() -> (
    wtransport::Connection,
    super::ClientEndpoint,
    u16,
    tokio::task::JoinHandle<(
        wtransport::Endpoint<wtransport::endpoint::endpoint_side::Server>,
        wtransport::Connection,
    )>,
) {
    use wtransport::{ClientConfig, Endpoint, Identity, ServerConfig};
    let identity = Identity::self_signed(["localhost", "127.0.0.1"]).expect("identity");
    let server = Endpoint::server(
        ServerConfig::builder()
            .with_bind_address(([127, 0, 0, 1], 0).into())
            .with_identity(identity)
            .build(),
    )
    .expect("server endpoint");
    let server_port = server.local_addr().expect("server addr").port();
    let accepted = tokio::spawn(async move {
        let request = server.accept().await.await.expect("incoming");
        let session = request.accept().await.expect("session");
        (server, session)
    });
    let client = Endpoint::client(
        ClientConfig::builder()
            .with_bind_address(([127, 0, 0, 1], 0).into())
            .with_no_cert_validation()
            .build(),
    )
    .expect("client endpoint");
    let client_port = client.local_addr().expect("client addr").port();
    let conn = tokio::time::timeout(
        std::time::Duration::from_secs(10),
        client.connect(format!("https://127.0.0.1:{server_port}")),
    )
    .await
    .expect("connect in time")
    .expect("connect");
    (conn, client, client_port, accepted)
}

/// Whether the UDP port is free again, polled until `deadline`.
async fn udp_port_released(port: u16, deadline: std::time::Duration) -> bool {
    let until = tokio::time::Instant::now() + deadline;
    loop {
        if std::net::UdpSocket::bind(("127.0.0.1", port)).is_ok() {
            return true;
        }
        if tokio::time::Instant::now() >= until {
            return false;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
}

/// The session close path, minus the napi handle: the connection is
/// recorded as closing, the session is closed, and every other holder lets
/// go. Nothing else touches the closing registry afterwards.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_recorded_close_lets_go_of_the_client_socket_without_a_later_close_or_flush() {
    let (conn, endpoint, port, accepted) = loopback_client_connection().await;
    let _server = accepted.await.expect("accept task");
    super::note_closing_connection(&conn, Some(&Arc::new(endpoint)));
    conn.close_session(0, "");
    drop(conn);
    assert!(
        udp_port_released(port, std::time::Duration::from_secs(5)).await,
        "the closing registry still holds the client socket on port {port}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_flush_returns_once_the_close_is_out_rather_than_at_the_age_limit() {
    let (conn, endpoint, _port, accepted) = loopback_client_connection().await;
    let _server = accepted.await.expect("accept task");
    super::note_closing_connection(&conn, Some(&Arc::new(endpoint)));
    conn.close_session(0, "");
    let started = std::time::Instant::now();
    let left = tokio::task::spawn_blocking(|| {
        super::wait_until_drained(
            super::prune_closing_connections,
            super::CLOSE_IN_FLIGHT_LIMIT,
        )
    })
    .await
    .expect("flush");
    assert_eq!(left, 0);
    assert!(
        started.elapsed() < super::CLOSE_IN_FLIGHT_LIMIT / 2,
        "the flush waited {:?}, as if the close were never seen to go out",
        started.elapsed()
    );
}

#[tokio::test]
async fn connection_gone_waits_until_marked() {
    let gone = super::session_transport::ConnectionGone::pending();
    assert!(
        timeout(Duration::from_millis(50), gone.wait())
            .await
            .is_err(),
        "a pending connection must not read as gone"
    );
    gone.mark();
    timeout(Duration::from_millis(500), gone.wait())
        .await
        .expect("a marked connection reads as gone");
    gone.mark();
    timeout(Duration::from_millis(500), gone.wait())
        .await
        .expect("marking twice keeps it gone");
}

#[tokio::test]
async fn a_detached_transport_is_gone_at_once() {
    let transport = super::SessionTransport::default();
    assert!(transport.conn().is_none());
    timeout(Duration::from_millis(500), transport.gone.wait())
        .await
        .expect("a transport with no connection has nothing to wait for");
}

#[tokio::test]
async fn a_session_transport_reads_gone_only_once_marked() {
    let (conn, endpoint, _port, accepted) = loopback_client_connection().await;
    let _server = accepted.await.expect("accept task");
    let transport = super::SessionTransport::new(conn, Some(Arc::new(endpoint)));
    assert!(
        timeout(Duration::from_millis(50), transport.gone.wait())
            .await
            .is_err()
    );
    transport.release();
    assert!(transport.conn().is_none());
    transport.gone.mark();
    timeout(Duration::from_millis(500), transport.gone.wait())
        .await
        .expect("marked gone after release");
}

fn line_send_state(capacity: usize) -> (super::ClientDatagramSendState, mpsc::Receiver<Vec<u8>>) {
    let (tx, rx) = mpsc::channel::<Vec<u8>>(capacity);
    let state = super::ClientDatagramSendState {
        tx,
        closed: Arc::new(AtomicBool::new(false)),
        client_metrics: Arc::new(ClientMetrics::default()),
        datagram_budget_bytes: 1 << 20,
        backpressure_timeout_ms: 2000,
        max_datagram_size: 1200,
        line: Arc::default(),
        transport: Arc::default(),
    };
    (state, rx)
}

fn join_uncharged(line: &Arc<super::ClientSendLine>) -> super::ClientLinePlace {
    super::ClientSendLine::join_charged(line, 0, u64::MAX, false).expect("nothing charged")
}

#[test]
fn waiting_client_sends_are_charged_up_to_the_budget_and_give_it_back_on_drop() {
    let line = Arc::new(super::ClientSendLine::default());
    let a = super::ClientSendLine::join_charged(&line, 60, 100, false).expect("within");
    let b = super::ClientSendLine::join_charged(&line, 40, 100, false).expect("at the cap");
    assert_eq!(line.bytes_waiting(), 100);
    assert!(
        super::ClientSendLine::join_charged(&line, 1, 100, false).is_none(),
        "one byte over the cap is refused before any copy"
    );
    assert!(
        super::ClientSendLine::join_charged(&line, 1, 100, true).is_none(),
        "a batch is let past the cap only on an idle line"
    );
    // Part given back by a reservation, the rest by the drop, never twice.
    a.uncharge(10);
    assert_eq!(line.bytes_waiting(), 90);
    a.uncharge(100);
    assert_eq!(line.bytes_waiting(), 40);
    drop(a);
    assert_eq!(line.bytes_waiting(), 40);
    drop(b);
    assert_eq!(line.bytes_waiting(), 0);
    assert!(line.is_empty());
}

#[test]
fn a_batch_over_the_budget_goes_in_on_an_idle_line_and_then_holds_the_line() {
    let line = Arc::new(super::ClientSendLine::default());
    let big = super::ClientSendLine::join_charged(&line, 500, 100, true).expect("idle line");
    assert_eq!(line.bytes_waiting(), 500);
    assert!(
        super::ClientSendLine::join_charged(&line, 1, 100, false).is_none(),
        "a single send waiting behind an oversized batch is refused"
    );
    assert!(super::ClientSendLine::join_charged(&line, 1, 100, true).is_none());
    drop(big);
    assert!(super::ClientSendLine::join_charged(&line, 1, 100, false).is_some());
}

#[test]
fn a_batch_charges_only_the_prefix_one_call_carries() {
    let cap = crate::datagram_batch::DATAGRAM_BATCH_MAX as usize;
    assert_eq!(
        crate::datagram_batch::batch_charge(std::iter::repeat_n(10, cap + 5)),
        10 * cap as u64
    );
    assert_eq!(crate::datagram_batch::batch_charge([3, 4].into_iter()), 7);
}

#[tokio::test]
async fn each_sent_element_moves_its_charge_to_the_queue_and_a_failure_returns_the_rest() {
    let (state, mut rx) = line_send_state(8);
    let place = super::ClientSendLine::join_charged(&state.line, 30, 100, true).expect("idle");
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    state
        .send_one(vec![0; 10], deadline, Some(&place))
        .await
        .expect("sent");
    assert_eq!(state.line.bytes_waiting(), 20);
    assert_eq!(
        state.client_metrics.queued_bytes.load(Ordering::Relaxed),
        10
    );
    // Element k fails (oversized): what it and the rest were charged returns
    // with the place, and nothing is counted twice.
    let err = state
        .send_one(vec![0; 1300], deadline, Some(&place))
        .await
        .expect_err("oversized");
    assert_eq!(err.to_string(), "E_QUEUE_FULL");
    assert_eq!(state.line.bytes_waiting(), 20);
    drop(place);
    assert_eq!(state.line.bytes_waiting(), 0);
    assert_eq!(rx.recv().await.map(|b| b.len()), Some(10));
}

/// The sender's tail closes the channel before draining it, so a send that
/// races the session end is refused and leaves nothing counted.
#[tokio::test]
async fn the_sender_tail_refuses_late_sends_and_releases_every_byte() {
    let (state, mut rx) = line_send_state(8);
    let queued = || state.client_metrics.queued_bytes.load(Ordering::Relaxed);
    assert_eq!(state.try_send_one(b"early"), Ok(()));
    assert_eq!(queued(), 5);
    super::datagrams::close_and_release(&mut rx, &state.client_metrics);
    assert_eq!(queued(), 0, "the drain left bytes counted");
    assert_eq!(
        state.try_send_one(b"late"),
        Err(crate::session::SendRefusal::SessionClosed),
        "a send after the tail was queued"
    );
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    state
        .send_one(b"waiting".to_vec(), deadline, None)
        .await
        .expect_err("a waiting send after the tail");
    assert_eq!(queued(), 0, "a late send kept its bytes counted");
}

#[tokio::test]
async fn a_client_send_that_times_out_in_line_returns_its_charge() {
    let (state, _rx) = line_send_state(1);
    let ahead = join_uncharged(&state.line);
    let place = super::ClientSendLine::join_charged(&state.line, 5, 100, false).expect("within");
    let deadline = tokio::time::Instant::now() + Duration::from_millis(30);
    let err = state
        .send_one(vec![1; 5], deadline, Some(&place))
        .await
        .expect_err("the place ahead never leaves");
    assert_eq!(err.to_string(), "E_BACKPRESSURE_TIMEOUT");
    drop(place);
    assert_eq!(state.line.bytes_waiting(), 0);
    drop(ahead);
}

#[tokio::test]
async fn the_client_send_line_serves_places_in_join_order() {
    let line = Arc::new(super::ClientSendLine::default());
    assert!(line.is_empty());
    let first = join_uncharged(&line);
    let second = join_uncharged(&line);
    let third = join_uncharged(&line);
    let soon = tokio::time::Instant::now() + Duration::from_millis(30);
    assert!(!second.wait_turn(soon).await);
    let later = tokio::time::Instant::now() + Duration::from_millis(500);
    assert!(first.wait_turn(later).await);
    // A place leaving from the middle gives nobody a turn.
    drop(second);
    assert!(
        !third
            .wait_turn(tokio::time::Instant::now() + Duration::from_millis(30))
            .await
    );
    let waiting = tokio::spawn(async move { third.wait_turn(later).await });
    tokio::task::yield_now().await;
    drop(first);
    assert!(waiting.await.expect("join"));
    assert!(line.is_empty());
}

#[tokio::test]
async fn a_client_send_made_while_one_waits_goes_behind_it() {
    let (state, _rx) = line_send_state(4);
    let place = join_uncharged(&state.line);
    assert_eq!(
        state.try_send_one(b"x"),
        Err(crate::session::SendRefusal::WouldBlock)
    );
    drop(place);
    assert_eq!(state.try_send_one(b"x"), Ok(()));
}

#[tokio::test]
async fn parked_client_sends_leave_in_call_order_whatever_order_they_run_in() {
    let (state, mut rx) = line_send_state(1);
    let state = Arc::new(state);
    assert_eq!(state.try_send_one(&[0]), Ok(()));
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    let places: Vec<_> = (1u8..=5)
        .map(|tag| (tag, join_uncharged(&state.line)))
        .collect();
    let mut sends = Vec::new();
    for (tag, place) in places.into_iter().rev() {
        let state = Arc::clone(&state);
        sends.push(tokio::spawn(async move {
            state.send_one(vec![tag], deadline, Some(&place)).await
        }));
    }
    let mut order = Vec::new();
    for _ in 0..6 {
        let item = timeout(Duration::from_secs(2), rx.recv())
            .await
            .expect("a datagram")
            .expect("channel open");
        order.push(item[0]);
    }
    for send in sends {
        send.await.expect("join").expect("sent");
    }
    assert_eq!(order, vec![0, 1, 2, 3, 4, 5]);
}

#[tokio::test]
async fn a_parked_client_send_times_out_while_waiting_for_its_turn() {
    let (state, _rx) = line_send_state(1);
    let ahead = join_uncharged(&state.line);
    let place = join_uncharged(&state.line);
    let deadline = tokio::time::Instant::now() + Duration::from_millis(30);
    let err = state
        .send_one(vec![1], deadline, Some(&place))
        .await
        .expect_err("the place ahead never leaves");
    assert_eq!(err.to_string(), "E_BACKPRESSURE_TIMEOUT");
    drop(ahead);
}

#[test]
fn the_reported_queued_bytes_add_the_stream_budget_to_the_datagram_budget() {
    let metrics = ClientMetrics::default();
    assert_eq!(metrics.queued_bytes_total(), 0);
    metrics.queued_bytes.store(7, Ordering::Relaxed);
    metrics
        .stream_budget
        .queued_bytes
        .store(1000, Ordering::Relaxed);
    metrics
        .stream_budget
        .queued_bytes_send
        .store(300, Ordering::Relaxed);
    assert_eq!(metrics.queued_bytes_total(), 1307);
}

/// A datagram that does not fit the session's datagram budget is dropped and
/// counted, so `getStats().datagrams.droppedIncoming` can report it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_datagram_over_the_budget_is_dropped_and_counted() {
    let h = DatagramTestHarness::new("budget-drop-count", 16, 2 * PAYLOAD as u64);
    let wire = Arc::new(TokioMutex::new({
        let (wire_tx, wire_rx) = mpsc::channel::<bytes::Bytes>(8);
        for tag in 0..5u8 {
            wire_tx.try_send(payload(tag)).expect("wire slot");
        }
        drop(wire_tx);
        wire_rx
    }));
    let tx = h.sender().clone();
    let rx = Arc::clone(&h.rx);
    let metrics = Arc::clone(&h.metrics);
    let closed = Arc::clone(&h.closed);
    let notify = Arc::clone(&h.lifecycle_notify);
    timeout(
        TEARDOWN_BOUND,
        run_client_datagram_forwarder(
            move || {
                let source = Arc::clone(&wire);
                async move { source.lock().await.recv().await }
            },
            tx,
            rx,
            metrics,
            2 * PAYLOAD as u64,
            closed,
            notify,
        ),
    )
    .await
    .expect("the forwarder runs its source dry");
    assert_eq!(h.queued_bytes(), 2 * PAYLOAD as u64);
    assert_eq!(h.metrics.datagrams_dropped.load(Ordering::Relaxed), 3);
}

/// A peer that ends the session but keeps the QUIC connection (a wasm server
/// does) never ends the datagram source. The forwarder must still leave on the
/// close instead of parking in the receive until the connection goes.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_close_ends_a_forwarder_parked_on_a_silent_connection() {
    let h = DatagramTestHarness::new("silent-source", 16, 1 << 20);
    let (done_guard, forwarder_exited) = ForwarderDoneGuard::new();
    let tx = h.sender().clone();
    let rx = Arc::clone(&h.rx);
    let metrics = Arc::clone(&h.metrics);
    let closed = Arc::clone(&h.closed);
    let notify = Arc::clone(&h.lifecycle_notify);
    let forwarder = tokio::spawn(async move {
        let _done = done_guard;
        run_client_datagram_forwarder(
            std::future::pending::<Option<bytes::Bytes>>,
            tx,
            rx,
            metrics,
            1 << 20,
            closed,
            notify,
        )
        .await;
    });
    tokio::time::sleep(Duration::from_millis(20)).await;

    let started = tokio::time::Instant::now();
    timeout(
        TEARDOWN_BOUND,
        settle_client_receive_accounting_after_close(
            &h.rx,
            &h.metrics,
            &h.closed,
            &h.lifecycle_notify,
            forwarder_exited,
            || {},
        ),
    )
    .await
    .expect("teardown is bounded");
    assert!(
        started.elapsed() < super::FORWARDER_EXIT_WAIT / 2,
        "the forwarder must exit on the close, took {:?}",
        started.elapsed()
    );
    timeout(TEARDOWN_BOUND, forwarder)
        .await
        .expect("the forwarder task ends")
        .expect("forwarder task");
}

/// Counts what an environment's teardown takes back from a session.
#[derive(Default)]
struct TeardownCallback(std::sync::atomic::AtomicUsize);

impl crate::tsfn_slot::Abandon for TeardownCallback {
    fn abandon(&self) {
        self.0.fetch_add(1, Ordering::SeqCst);
    }
}

fn note_session(harness: &DatagramTestHarness, env_key: usize) -> Arc<TeardownCallback> {
    let callback = Arc::new(TeardownCallback::default());
    super::env_teardown::note_open(
        &harness.handle.id,
        env_key,
        super::env_teardown::SessionTeardown {
            close: Arc::downgrade(&harness.handle.close_tx),
            callbacks: vec![Arc::clone(&callback) as Arc<dyn crate::tsfn_slot::Abandon>],
        },
    );
    assert!(
        !insert_registry_entry(&CLIENT_HANDLE_REGISTRY, harness.handle.clone()).poison_recovered
    );
    callback
}

/// A torn-down environment closes every session it still holds: one whose
/// connect callback never ran is closed and dropped from the registry, and
/// one JavaScript took is told to close, since a runtime that never finalizes
/// the handle (Deno 2.9) would never drop its close signal. Each session's
/// callbacks are taken back first. Another environment's session is left be.
#[test]
fn an_environment_teardown_closes_every_session_it_still_holds() {
    use super::env_teardown::{is_noted, release_env};
    let untaken = DatagramTestHarness::new("teardown-untaken", 1, 1024);
    let mut taken = DatagramTestHarness::new("teardown-taken", 1, 1024);
    let mut other = DatagramTestHarness::new("teardown-other-env", 1, 1024);
    let env_key = 0x5eed_usize;
    let untaken_callback = note_session(&untaken, env_key);
    let taken_callback = note_session(&taken, env_key);
    let other_callback = note_session(&other, 0x5eee);
    let held = super::connect_napi::take_client_session_inner("teardown-taken".into())
        .expect("take")
        .expect("the taken handle");
    assert!(
        is_noted("teardown-taken"),
        "a taken live session stays noted"
    );

    release_env(env_key);

    assert!(
        CLIENT_HANDLE_REGISTRY
            .lock()
            .expect("registry lock")
            .get("teardown-untaken")
            .is_none()
    );
    assert!(
        untaken.closed.load(Ordering::Relaxed),
        "the untaken one closes"
    );
    assert!(
        taken._close_rx.has_changed().expect("close signal"),
        "the taken session is told to close"
    );
    assert_eq!(taken._close_rx.borrow_and_update().0, 0);
    for (callback, label) in [(&untaken_callback, "untaken"), (&taken_callback, "taken")] {
        assert_eq!(
            callback.0.load(Ordering::SeqCst),
            1,
            "{label} callbacks taken back"
        );
    }
    assert!(!is_noted("teardown-untaken") && !is_noted("teardown-taken"));
    assert!(
        is_noted("teardown-other-env"),
        "another environment's is left be"
    );
    assert_eq!(other_callback.0.load(Ordering::SeqCst), 0);
    assert!(!other._close_rx.has_changed().expect("other close signal"));
    drop(held);
    let _ = other._close_rx.borrow_and_update();
    super::env_teardown::forget("teardown-other-env");
    let _ = CLIENT_HANDLE_REGISTRY
        .lock()
        .expect("registry lock")
        .remove("teardown-other-env");
}

/// A session leaves its environment's keeping when it ends taken, or when it
/// is taken after it ended; an untaken one that ends stays noted, so the
/// teardown can still drop it from the registry if the take never comes.
#[test]
fn a_session_is_forgotten_once_it_has_ended_and_been_taken() {
    use super::env_teardown::is_noted;
    use super::registry::note_session_ended;
    let env_key = 0x5eef_usize;
    let ends_taken = DatagramTestHarness::new("teardown-ends-taken", 1, 1024);
    let ends_untaken = DatagramTestHarness::new("teardown-ends-untaken", 1, 1024);
    note_session(&ends_taken, env_key);
    note_session(&ends_untaken, env_key);

    let _held =
        super::connect_napi::take_client_session_inner("teardown-ends-taken".into()).expect("take");
    assert!(is_noted("teardown-ends-taken"), "live after its take");
    ends_taken.closed.store(true, Ordering::Release);
    note_session_ended("teardown-ends-taken");
    assert!(
        !is_noted("teardown-ends-taken"),
        "forgotten when it ends taken"
    );

    ends_untaken.closed.store(true, Ordering::Release);
    note_session_ended("teardown-ends-untaken");
    assert!(
        is_noted("teardown-ends-untaken"),
        "an untaken end stays noted"
    );
    let _late = super::connect_napi::take_client_session_inner("teardown-ends-untaken".into())
        .expect("take");
    assert!(
        !is_noted("teardown-ends-untaken"),
        "forgotten when taken after it ended"
    );
}

#[test]
fn callback_cleanup_reports_only_recovered_registry_poison() {
    if std::env::var_os("WT_TEST_DIAGNOSTIC_CHILD").is_some() {
        handle_connect_callback_status(Some("healthy-control"), napi::Status::Closing);
        let poisoned = std::panic::catch_unwind(|| {
            let _guard = CLIENT_HANDLE_REGISTRY.lock().unwrap();
            panic!("isolated registry poison");
        });
        assert!(poisoned.is_err());
        assert!(CLIENT_HANDLE_REGISTRY.is_poisoned());
        handle_connect_callback_status(Some("poisoned-control"), napi::Status::Closing);
        return;
    }
    let stderr = crate::lib_tests::diagnostic_child(false);
    let diagnostics: Vec<_> = stderr
        .lines()
        .filter(|line| line.contains("client handle registry mutex was poisoned"))
        .collect();
    assert_eq!(
        diagnostics,
        [
            "webtransport-native: connect callback cleanup client handle registry mutex was poisoned; recovered entry mutation for poisoned-control"
        ]
    );
}

#[test]
fn disconnected_client_close_reports_the_lost_signal() {
    if std::env::var_os("WT_TEST_DIAGNOSTIC_CHILD").is_none() {
        let diagnostic = crate::lib_tests::diagnostic_child(true);
        assert_eq!(
            diagnostic
                .matches("client close signal channel closed (expected)")
                .count(),
            1,
            "{diagnostic}"
        );
        return;
    }
    let (tx, rx) = watch::channel((0u32, String::new()));
    drop(rx);
    let handle = ClientSessionHandle {
        id: "detached".into(),
        peer_ip: "127.0.0.1".into(),
        peer_port: 4433,
        dgram_send_tx: mpsc::channel(1).0,
        dgram_recv_rx: Arc::new(TokioMutex::new(mpsc::channel(1).1)),
        datagram_budget_bytes: 1024,
        backpressure_timeout_ms: 50,
        max_datagram_size: 1200,
        stream_open_bi_tx: mpsc::channel(1).0,
        stream_open_uni_tx: mpsc::channel(1).0,
        stream_accept_bi_tx: mpsc::channel(1).0,
        stream_accept_uni_tx: mpsc::channel(1).0,
        close_tx: Arc::new(tx),
        client_metrics: Arc::default(),
        closed: Arc::default(),
        datagram_lifecycle_notify: Arc::default(),
        transport: Arc::default(),
        send_line: Arc::default(),
        zero_rtt: None,
    };
    handle.initiate_close(5, "bye".into());
    assert!(handle.closed.load(Ordering::SeqCst));
}

#[tokio::test]
async fn connect_dispatch_retains_only_the_requested_endpoint_owner() {
    // Pool metrics and ticket state are global. Never perturb concurrent tests.
    if std::env::var_os("WT_TEST_DIAGNOSTIC_CHILD").is_none() {
        crate::lib_tests::diagnostic_child(false);
        return;
    }
    use wtransport::{Endpoint, Identity, ServerConfig};
    for (pooled, early) in [(true, false), (false, true), (false, false)] {
        let server = Endpoint::server(
            ServerConfig::builder()
                .with_bind_address(([127, 0, 0, 1], 0).into())
                .with_identity(Identity::self_signed(["localhost", "127.0.0.1"]).unwrap())
                .build(),
        )
        .unwrap();
        let addr = server.local_addr().unwrap();
        let accept = async { server.accept().await.await.unwrap().accept().await.unwrap() };
        let opts =
            json!({"allowPooling":pooled,"enable0Rtt":early,"tls":{"insecureSkipVerify":true}});
        let url = format!("https://{addr}/");
        let client = parse_client_limits(&opts).expect("valid limits");
        let dial = super::run_connect(&url, opts, client);
        let (_peer, result) =
            tokio::time::timeout(Duration::from_secs(4), async { tokio::join!(accept, dial) })
                .await
                .expect("loopback handshake");
        let connected = result.unwrap();
        assert_eq!(connected.release_guard.is_some(), pooled);
        assert_eq!(connected.endpoint.is_some(), !pooled);
        assert_eq!(connected.zero_rtt.is_some(), early);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn client_receive_retains_only_large_payloads_below_queue_depth_cap() {
    let (client, _client_endpoint, _, accepted) = loopback_client_connection().await;
    let timeout = std::time::Duration::from_secs(5);
    let (_server_endpoint, server) = tokio::time::timeout(timeout, accepted)
        .await
        .unwrap()
        .unwrap();
    let enabled = std::env::var("WEBTRANSPORT_CLIENT_DATAGRAM_RETAIN").as_deref() != Ok("0");
    for (len, depth, retained) in [(749, 63, false), (750, 63, enabled), (750, 64, false)] {
        let bytes = vec![0x42; len];
        server.send_datagram(&bytes).unwrap();
        let packet = tokio::time::timeout(timeout, client.receive_datagram())
            .await
            .unwrap()
            .unwrap();
        // Keep a clone alive so an allocator cannot recycle the old address.
        let original = packet.payload();
        let output = super::datagrams::client_recv_payload(packet, depth);
        assert_eq!(output.as_ref(), bytes.as_slice());
        assert_eq!(
            output.as_ptr() == original.as_ptr(),
            retained,
            "length={len} depth={depth}"
        );
    }
}

#[test]
fn teardown_reports_only_recovered_registry_poison() {
    use super::env_teardown::{SessionTeardown, note_open, release_env};
    let note_untaken = |id: &str, env_key| {
        let session = SessionTeardown {
            close: std::sync::Weak::new(),
            callbacks: Vec::new(),
        };
        note_open(id, env_key, session);
    };
    if std::env::var_os("WT_TEST_DIAGNOSTIC_CHILD").is_some() {
        note_untaken("healthy-teardown", 1);
        release_env(1);
        let poisoned = std::panic::catch_unwind(|| {
            let _guard = CLIENT_HANDLE_REGISTRY.lock().unwrap();
            panic!("isolated teardown poison");
        });
        assert!(poisoned.is_err());
        assert!(CLIENT_HANDLE_REGISTRY.is_poisoned());
        note_untaken("poisoned-teardown", 2);
        release_env(2);
        release_env(2);
        return;
    }
    let stderr = crate::lib_tests::diagnostic_child(false);
    let diagnostics: Vec<_> = stderr
        .lines()
        .filter(|line| line.contains("client handle registry mutex was poisoned"))
        .collect();
    assert_eq!(diagnostics.len(), 1, "{diagnostics:?}");
    let recovery = diagnostics[0];
    assert!(recovery.contains("environment teardown"), "{recovery}");
    assert!(
        recovery
            .split(|c: char| !c.is_ascii_alphanumeric() && c != '-')
            .any(|token| token == "poisoned-teardown"),
        "{recovery}"
    );
}

#[test]
fn environment_registration_installs_once_and_retries_failed_hooks() {
    use crate::env_teardown::register_once;

    let hooked = std::sync::Mutex::new(std::collections::HashSet::new());
    let mut installed = Vec::new();
    let mut install = |key| {
        installed.push(key);
        Ok::<_, &str>(())
    };
    for key in [7, 7, 8] {
        assert_eq!(register_once(&hooked, key, &mut install), Ok(key));
    }
    assert_eq!(installed, [7, 8], "install once per distinct environment");

    let failed = register_once(&hooked, 9, |_| Err::<(), _>("hook refused"));
    assert_eq!(failed, Err("hook refused"));
    register_once(&hooked, 9, |key| {
        installed.push(key);
        Ok::<_, &str>(())
    })
    .unwrap();
    assert_eq!(installed, [7, 8, 9], "retry a failed hook installation");
}

#[tokio::test]
async fn overflow_preserves_fifo_and_recovers_after_a_read() {
    let h = DatagramTestHarness::new("client-overflow", 2, 16);
    let send = |b| super::datagram_read::offer_received(h.sender(), &h.metrics, 16, b, || false);
    assert!(send(payload(1)));
    assert!(send(bytes::Bytes::from_static(&[0; 9])));
    assert_eq!(h.sender().capacity(), 1, "byte refusal returned permit");
    assert!(send(payload(2)));
    assert!(send(bytes::Bytes::new()));
    assert!(send(payload(3)));
    assert_eq!(
        h.metrics.datagrams_in.load(Ordering::Relaxed),
        2,
        "accepted only"
    );
    assert_eq!(
        h.metrics.datagrams_dropped.load(Ordering::Relaxed),
        3,
        "one byte and two slot refusals"
    );
    assert_eq!(h.queued_bytes(), 16, "only accepted payloads charged");
    assert_eq!(
        timeout(BOUND, h.read_state().read_one()).await.unwrap(),
        Some(payload(1))
    );
    assert!(send(payload(4)));
    assert_eq!(
        timeout(BOUND, h.read_state().read_batch(8)).await.unwrap(),
        Some(vec![payload(2), payload(4)])
    );
    assert_eq!(h.metrics.datagrams_in.load(Ordering::Relaxed), 3);
    assert_eq!(h.metrics.datagrams_dropped.load(Ordering::Relaxed), 3);
    assert_eq!(h.queued_bytes(), 0);
}

#[tokio::test]
async fn close_either_side_of_last_check_settles_one_charge() {
    for before_check in [true, false] {
        let h = DatagramTestHarness::new("handoff-race", 1, 8);
        let sent =
            super::datagram_read::offer_received(h.sender(), &h.metrics, 8, payload(7), || {
                assert_eq!(h.queued_bytes(), 8);
                assert_eq!(h.sender().capacity(), 0);
                let prior = h.closed.load(Ordering::Acquire);
                mark_client_closed_and_notify(&h.closed, &h.lifecycle_notify);
                // Model a terminal drain just before the check, or immediately after the load.
                super::drain_and_refund_queued_datagrams(&mut h.rx.try_lock().unwrap(), &h.metrics);
                if before_check {
                    h.closed.load(Ordering::Acquire)
                } else {
                    prior
                }
            });
        assert_eq!(sent, !before_check, "last close check decides handoff");
        assert_eq!(
            h.queued_bytes(),
            if sent { 8 } else { 0 },
            "refund only abandoned handoff"
        );
        assert_eq!(
            h.metrics.datagrams_in.load(Ordering::Relaxed),
            u64::from(sent)
        );
        assert_eq!(h.metrics.datagrams_dropped.load(Ordering::Relaxed), 0);
        timeout(
            BOUND,
            run_client_datagram_forwarder(
                || async { panic!("closed forwarder polled wire") },
                h.sender().clone(),
                h.rx.clone(),
                h.metrics.clone(),
                8,
                h.closed.clone(),
                h.lifecycle_notify.clone(),
            ),
        )
        .await
        .unwrap();
        assert_eq!(h.queued_bytes(), 0, "final drain owns raced handoff");
        assert_eq!(h.sender().capacity(), 1);
    }
}

#[tokio::test]
async fn ready_ingress_yields_during_acceptance_and_both_refusal_modes() {
    use std::{
        future::Future,
        task::{Context, Waker},
    };
    for (capacity, budget, accepted) in [(100, 800, 64), (1, 800, 1), (100, 1, 0)] {
        let h = DatagramTestHarness::new("client-ready-source", capacity, budget);
        let pulled = std::cell::Cell::new(0);
        let mut forward = std::pin::pin!(run_client_datagram_forwarder(
            || {
                let index = pulled.get();
                pulled.set(index + 1);
                std::future::ready((index < 96).then(|| payload(index as u8)))
            },
            h.sender().clone(),
            h.rx.clone(),
            h.metrics.clone(),
            budget,
            h.closed.clone(),
            h.lifecycle_notify.clone()
        ));
        assert!(
            forward
                .as_mut()
                .poll(&mut Context::from_waker(Waker::noop()))
                .is_pending(),
            "ready source monopolized runtime"
        );
        assert_eq!(pulled.get(), 64, "bounded client receive burst");
        assert_eq!(h.metrics.datagrams_in.load(Ordering::Relaxed), accepted);
        assert_eq!(
            h.metrics.datagrams_dropped.load(Ordering::Relaxed),
            64 - accepted
        );
        mark_client_closed_and_notify(&h.closed, &h.lifecycle_notify);
        timeout(BOUND, forward).await.unwrap();
        assert_eq!(pulled.get(), 64);
        assert_eq!(h.queued_bytes(), 0);
    }
}

/// One oversized datagram used to end the client's send loop, so every later
/// send failed on a session that was still open.
#[tokio::test]
async fn a_client_payload_over_the_path_maximum_is_refused_and_later_sends_go_out() {
    let (conn, endpoint, _port, accepted) = loopback_client_connection().await;
    let (_server_endpoint, server) = accepted.await.expect("accept task");
    let over = vec![7u8; 20_000];
    assert!(conn.max_datagram_size().expect("datagrams") < over.len());
    let (mut state, rx) = line_send_state(4);
    state.max_datagram_size = 60_000;
    state.transport = Arc::new(super::SessionTransport::new(
        conn.clone(),
        Some(Arc::new(endpoint)),
    ));
    let (_ended_tx, ended) = tokio::sync::watch::channel(false);
    tokio::spawn(super::run_client_datagram_sender(
        conn,
        rx,
        Arc::clone(&state.client_metrics),
        ended,
    ));
    let queued = || state.client_metrics.queued_bytes.load(Ordering::Relaxed);
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);

    // The path can shrink between admission and the send: the loop skips it.
    state
        .client_metrics
        .queued_bytes
        .fetch_add(over.len() as u64, Ordering::Relaxed);
    state
        .tx
        .send(over.clone())
        .await
        .expect("send loop running");
    state
        .send_one(b"first".to_vec(), deadline, None)
        .await
        .expect("queued");
    let next = async || {
        timeout(Duration::from_secs(5), server.receive_datagram())
            .await
            .expect("later sends must still go out")
            .expect("session open")
    };
    assert_eq!(&*next().await, b"first");

    assert_eq!(
        state.try_send_one(&over),
        Err(crate::session::SendRefusal::QueueFull)
    );
    let refused = state.send_one(over, deadline, None).await.unwrap_err();
    assert_eq!(refused.to_string(), "E_QUEUE_FULL");
    assert_eq!(queued(), 0);
    assert_eq!(state.try_send_one(b"last"), Ok(()));
    assert_eq!(&*next().await, b"last");
    assert_eq!(
        state.client_metrics.datagrams_out.load(Ordering::Relaxed),
        2
    );
}

/// Two first connects at once read the trust store once, and the client
/// runtime's one worker keeps running while they wait for it.
#[tokio::test(flavor = "current_thread")]
async fn the_first_trust_store_read_leaves_the_client_worker_running() {
    use std::sync::atomic::AtomicUsize;
    static ROOTS: std::sync::OnceLock<super::tls::Roots> = std::sync::OnceLock::new();
    static LOADS: AtomicUsize = AtomicUsize::new(0);
    fn slow_load() -> super::tls::Roots {
        LOADS.fetch_add(1, Ordering::SeqCst);
        std::thread::sleep(Duration::from_millis(300));
        Vec::new()
    }
    let ticks = Arc::new(AtomicUsize::new(0));
    let ticker = tokio::spawn({
        let ticks = Arc::clone(&ticks);
        async move {
            loop {
                tokio::time::sleep(Duration::from_millis(10)).await;
                ticks.fetch_add(1, Ordering::SeqCst);
            }
        }
    });
    let (a, b) = tokio::join!(
        super::tls::preload_roots(&ROOTS, slow_load),
        super::tls::preload_roots(&ROOTS, slow_load)
    );
    a.and(b).expect("loaded");
    ticker.abort();
    assert_eq!(
        LOADS.load(Ordering::SeqCst),
        1,
        "one read for both connects"
    );
    let ticks = ticks.load(Ordering::SeqCst);
    assert!(ticks >= 10, "the worker stalled: {ticks} ticks in 300 ms");
}

/// The preload parses the platform store as well as reading it, so the first
/// secure connect does not parse every root while holding the pool lock. The
/// store is process-wide, so this runs alone in a child process.
#[test]
fn the_platform_preload_leaves_the_parsed_store_ready() {
    if std::env::var_os("WT_TEST_DIAGNOSTIC_CHILD").is_none() {
        let mut command = std::process::Command::new(std::env::current_exe().unwrap());
        command.env("WT_TEST_DIAGNOSTIC_CHILD", "1");
        crate::lib_tests::run_exact_child(
            command,
            std::thread::current().name().unwrap(),
            Duration::from_secs(30),
        )
        .unwrap_or_else(|reason| panic!("{reason}"));
        return;
    }
    assert!(
        !super::tls::platform_root_store_parsed(),
        "the child parsed the store before the preload"
    );
    let runtime = tokio::runtime::Builder::new_current_thread()
        .build()
        .expect("runtime");
    runtime
        .block_on(super::tls::preload_platform_roots(true))
        .expect("insecure preload");
    assert!(
        !super::tls::platform_root_store_parsed(),
        "an insecure preload parsed the store"
    );
    runtime
        .block_on(super::tls::preload_platform_roots(false))
        .expect("secure preload");
    assert!(
        super::tls::platform_root_store_parsed(),
        "platform store unparsed after the preload"
    );
}

#[tokio::test]
async fn the_first_trust_store_read_leaves_the_client_worker_running_safety() {
    use std::sync::{Mutex, OnceLock, mpsc};
    use tokio::sync::oneshot;
    static ROOTS: OnceLock<super::tls::Roots> = OnceLock::new();
    type Gate = (
        std::thread::ThreadId,
        oneshot::Sender<()>,
        mpsc::Receiver<()>,
    );
    static GATE: Mutex<Option<Gate>> = Mutex::new(None);
    fn load() -> super::tls::Roots {
        let (worker, entered, release) = GATE.lock().unwrap().take().expect("only one load");
        assert_ne!(worker, std::thread::current().id());
        entered.send(()).unwrap();
        release.recv().unwrap();
        Vec::new()
    }
    let (entered, waiting) = oneshot::channel();
    let (release, blocked) = mpsc::channel();
    *GATE.lock().unwrap() = Some((std::thread::current().id(), entered, blocked));
    let progress = tokio::spawn(async move {
        waiting.await.unwrap();
        assert!(ROOTS.get().is_none());
        release.send(()).unwrap();
    });
    let (a, b) = tokio::join!(
        super::tls::preload_roots(&ROOTS, load),
        super::tls::preload_roots(&ROOTS, load)
    );
    progress.await.unwrap();
    a.and(b).unwrap();
    assert!(ROOTS.get().unwrap().is_empty());
}
