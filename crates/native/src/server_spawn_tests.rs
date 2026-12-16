use super::{
    is_addr_in_use_error, map_startup_recv_timeout_error, should_retry_startup_error,
    spawn_server_instance, BindOptions, ShutdownOnDrop,
};
use crate::limits::Limits;
use crate::rate_limit::RateLimits;
use crate::server::wait_for_server_drain;
use crate::server::CloseDrainTiming;
use crate::server_metrics::ServerMetrics;
use crate::server_tls::build_default_dev_resolver;
use std::sync::Arc;
use std::time::Duration;

#[test]
fn startup_recv_helpers_cover_retry_and_timeout_branches() {
    assert!(should_retry_startup_error("Address already in use", 0, 2));
    assert!(!should_retry_startup_error("Address already in use", 1, 2));
    assert!(!should_retry_startup_error("connection refused", 0, 2));
    assert_eq!(
        map_startup_recv_timeout_error(std::sync::mpsc::RecvTimeoutError::Timeout),
        "server startup timed out"
    );
    assert_eq!(
        map_startup_recv_timeout_error(std::sync::mpsc::RecvTimeoutError::Disconnected),
        "server startup channel disconnected"
    );
}

#[test]
fn is_addr_in_use_error_matches_common_os_phrasing() {
    assert!(is_addr_in_use_error("Address already in use (os error 48)"));
    assert!(is_addr_in_use_error("bind: AddrInUse"));
    assert!(!is_addr_in_use_error("connection refused"));
}

#[test]
fn spawn_server_instance_binds_ephemeral_port_and_shuts_down() {
    let server_id = u64::MAX - 20;
    let metrics = Arc::new(ServerMetrics::default());
    let limits = Limits::default();
    let rate_limits = RateLimits::default();
    let resolver = build_default_dev_resolver().expect("dev resolver");
    // Bind port 0 and use the OS-reported port (no probe/drop TOCTOU).
    let (shutdown_tx, bound_port) = spawn_server_instance(
        server_id,
        Arc::clone(&metrics),
        &limits,
        &rate_limits,
        "127.0.0.1",
        0,
        &None,
        &None,
        resolver,
        crate::client::CongestionControlMode::Default,
        false,
        false,
        false,
        0,
        BindOptions::default(),
        3,
    )
    .expect("server should start");
    assert_ne!(bound_port, 0, "OS must assign a non-zero ephemeral port");
    let _shutdown = ShutdownOnDrop(Some(shutdown_tx));
    // Drain must observe idle after shutdown signal (no sessions accepted).
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("rt");
    drop(_shutdown);
    let drain = rt.block_on(wait_for_server_drain(
        &metrics,
        server_id,
        CloseDrainTiming {
            grace_period: Duration::from_millis(500),
            abort_period: Duration::from_millis(200),
            poll_interval: Duration::from_millis(10),
        },
    ));
    assert!(drain.is_none(), "unexpected drain diagnostic: {drain:?}");
}

#[test]
fn bind_socket_with_requested_send_buffer_sets_a_floor() {
    let socket =
        super::bind_socket_with_options("127.0.0.1:0".parse().expect("addr"), false, Some(65_536))
            .expect("send-buffer bind");
    let effective = socket2::Socket::from(socket)
        .send_buffer_size()
        .expect("send buffer size");
    assert!(
        effective >= 65_536,
        "effective send buffer {effective} below requested floor"
    );
}

#[test]
fn requested_send_buffer_rejects_an_undersized_effective_readback() {
    let err = super::validate_effective_send_buffer_floor(26_214_400, 8_388_608)
        .expect_err("undersized effective send buffer must fail closed");
    assert_eq!(err.kind(), std::io::ErrorKind::Other);
    assert!(
        err.to_string()
            .contains("effective UDP send buffer size 8388608 is below requested 26214400"),
        "unexpected error: {err}"
    );
}

#[test]
fn spawn_server_instance_reports_addr_in_use() {
    let held = std::net::UdpSocket::bind("127.0.0.1:0").expect("hold port");
    let port = held.local_addr().expect("addr").port();
    let server_id = u64::MAX - 21;
    let metrics = Arc::new(ServerMetrics::default());
    let err = spawn_server_instance(
        server_id,
        metrics,
        &Limits::default(),
        &RateLimits::default(),
        "127.0.0.1",
        port,
        &None,
        &None,
        build_default_dev_resolver().expect("dev resolver"),
        crate::client::CongestionControlMode::Default,
        false,
        false,
        false,
        0,
        BindOptions::default(),
        1,
    )
    .expect_err("port held by UDP socket should fail QUIC bind");
    assert!(is_addr_in_use_error(&err), "unexpected bind error: {err}");
}

#[test]
fn spawn_server_instance_retries_then_fails_on_addr_in_use() {
    let held = std::net::UdpSocket::bind("127.0.0.1:0").expect("hold port");
    let port = held.local_addr().expect("addr").port();
    let server_id = u64::MAX - 22;
    let started = std::time::Instant::now();
    let err = spawn_server_instance(
        server_id,
        Arc::new(ServerMetrics::default()),
        &Limits::default(),
        &RateLimits::default(),
        "127.0.0.1",
        port,
        &None,
        &None,
        build_default_dev_resolver().expect("dev resolver"),
        crate::client::CongestionControlMode::Default,
        false,
        false,
        false,
        0,
        BindOptions::default(),
        2,
    )
    .expect_err("held port must fail after retry");
    assert!(
        started.elapsed() >= std::time::Duration::from_millis(100),
        "missing retry backoff"
    );
    assert!(is_addr_in_use_error(&err), "unexpected bind error: {err}");
}

#[test]
fn spawn_server_instance_zero_retries_fails_immediately() {
    let err = spawn_server_instance(
        u64::MAX - 23,
        Arc::new(ServerMetrics::default()),
        &Limits::default(),
        &RateLimits::default(),
        "127.0.0.1",
        0,
        &None,
        &None,
        build_default_dev_resolver().expect("dev resolver"),
        crate::client::CongestionControlMode::Default,
        false,
        false,
        false,
        0,
        BindOptions::default(),
        0,
    )
    .expect_err("zero retries must fail without attempting bind");
    assert_eq!(err, "server startup failed");
}

/// SO_REUSEPORT lets a second socket join the port. What the kernel then
/// does with arriving packets is platform-owned (Linux hashes across the
/// group, BSD/macOS delivers to the last binder), so nothing here asserts
/// distribution — only that the group forms.
#[cfg(unix)]
#[test]
fn reuse_port_sockets_share_one_port() {
    let first = super::bind_reuse_port_socket("127.0.0.1:0".parse().expect("addr"))
        .expect("first reusePort bind");
    let addr = first.local_addr().expect("bound addr");
    let second = super::bind_reuse_port_socket(addr).expect("second reusePort bind");
    assert_eq!(second.local_addr().expect("bound addr"), addr);
}

#[cfg(unix)]
#[test]
fn plain_bind_cannot_join_a_reuse_port_group() {
    let held = super::bind_reuse_port_socket("127.0.0.1:0".parse().expect("addr"))
        .expect("reusePort bind");
    let addr = held.local_addr().expect("bound addr");
    let err = std::net::UdpSocket::bind(addr)
        .expect_err("a socket without SO_REUSEPORT must not join the group");
    assert_eq!(err.kind(), std::io::ErrorKind::AddrInUse);
}

/// The reference the reusePort socket must match: exactly what the fork's
/// `BindAddressConfig::bind_socket` does for `Ipv6DualStackConfig::OsDefault`
/// (fork `config.rs:1307-1335`) — socket2, no `set_only_v6` either way, then
/// bind. The only thing our path adds is `SO_REUSEPORT`.
#[cfg(unix)]
fn os_default_dual_stack_reference(addr: std::net::SocketAddr) -> bool {
    use socket2::{Domain, Protocol, Socket, Type};

    let domain = match addr {
        std::net::SocketAddr::V4(_) => Domain::IPV4,
        std::net::SocketAddr::V6(_) => Domain::IPV6,
    };
    let socket = Socket::new(domain, Type::DGRAM, Some(Protocol::UDP)).expect("reference socket");
    socket.bind(&addr.into()).expect("reference bind");
    socket.only_v6().expect("reference only_v6")
}

/// `with_bind_socket` skips the fork's own socket construction, so the
/// reusePort path has to land on the same dual-stack setting the plain
/// path produces: the OS default for a specific v6 address, and
/// dual-stack for the wildcard.
///
/// The reference is bound, not merely constructed, because IPV6_V6ONLY is
/// not a constant of the socket — Linux raises it at bind() time for a
/// *specific* v6 address (a socket bound to [::1] cannot carry v4 traffic)
/// while leaving it alone for the wildcard, and macOS does neither.
#[cfg(unix)]
#[test]
fn reuse_port_v6_specific_bind_matches_the_os_default_dual_stack_setting() {
    use socket2::Socket;

    let addr: std::net::SocketAddr = "[::1]:0".parse().expect("addr");
    let expected = os_default_dual_stack_reference(addr);
    let bound = super::bind_reuse_port_socket(addr).expect("v6 reusePort bind");
    assert!(bound.local_addr().expect("bound addr").is_ipv6());
    assert_eq!(
        Socket::from(bound).only_v6().expect("only_v6"),
        expected,
        "reusePort must leave IPV6_V6ONLY at the OS default for {addr}"
    );
}

#[test]
fn v6_wildcard_bind_is_dual_stack() {
    use socket2::Socket;

    let addr: std::net::SocketAddr = "[::]:0".parse().expect("addr");
    for reuse_port in [false, cfg!(unix)] {
        let bound =
            super::bind_socket_with_options(addr, reuse_port, None).expect("v6 wildcard bind");
        assert!(
            !Socket::from(bound).only_v6().expect("only_v6"),
            "[::] must bind dual-stack (reuse_port={reuse_port})"
        );
    }
}

#[test]
fn parse_bind_addr_accepts_ip_literals_only() {
    let ok = |host: &str| super::parse_bind_addr(host, 4433).expect(host);
    assert_eq!(ok("0.0.0.0"), "0.0.0.0:4433".parse().unwrap());
    assert_eq!(ok("127.0.0.1"), "127.0.0.1:4433".parse().unwrap());
    assert_eq!(ok("::"), "[::]:4433".parse().unwrap());
    assert_eq!(ok("[::1]"), "[::1]:4433".parse().unwrap());
    for bad in [
        "localhost",
        "example.com",
        "",
        "[::1",
        "127.0.0.1:80",
        "[127.0.0.1]x",
    ] {
        let err = super::parse_bind_addr(bad, 4433).expect_err(bad);
        assert!(err.starts_with("E_INVALID_ARGUMENT: "), "{err}");
    }
}

#[test]
fn only_the_v6_wildcard_binds_dual_stack() {
    for (addr, dual) in [
        ("[::]:1", true),
        ("[::1]:1", false),
        ("0.0.0.0:1", false),
        ("127.0.0.1:1", false),
    ] {
        let addr: std::net::SocketAddr = addr.parse().unwrap();
        assert_eq!(super::binds_dual_stack(&addr), dual, "{addr}");
    }
}

#[cfg(unix)]
#[test]
fn two_server_instances_bind_the_same_port_with_reuse_port() {
    let bind = BindOptions {
        reuse_port: true,
        ..Default::default()
    };
    let (first_tx, port) = spawn_server_instance(
        u64::MAX - 24,
        Arc::new(ServerMetrics::default()),
        &Limits::default(),
        &RateLimits::default(),
        "127.0.0.1",
        0,
        &None,
        &None,
        build_default_dev_resolver().expect("dev resolver"),
        crate::client::CongestionControlMode::Default,
        false,
        false,
        false,
        0,
        bind.clone(),
        1,
    )
    .expect("first reusePort server should start");
    let _first = ShutdownOnDrop(Some(first_tx));

    let (second_tx, second_port) = spawn_server_instance(
        u64::MAX - 25,
        Arc::new(ServerMetrics::default()),
        &Limits::default(),
        &RateLimits::default(),
        "127.0.0.1",
        port,
        &None,
        &None,
        build_default_dev_resolver().expect("dev resolver"),
        crate::client::CongestionControlMode::Default,
        false,
        false,
        false,
        0,
        bind,
        1,
    )
    .expect("second reusePort server should share the port");
    let _second = ShutdownOnDrop(Some(second_tx));
    assert_eq!(second_port, port);
}

/// The generator only proves itself against a real handshake: quinn's
/// `new_cid` loops until it draws an unused CID, and `validate()` is
/// consulted on every packet whose destination CID the endpoint does not
/// already know. A deterministic nonce or an over-strict validate would
/// show up here as a hang or a failed connect, not as a unit-test failure.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_client_handshakes_against_an_endpoint_issuing_quic_lb_cids() {
    use crate::quic_lb::QuicLbConfig;

    let server_id = vec![0x51, 0x1b];
    let bind = BindOptions {
        reuse_port: false,
        quic_lb: Some(QuicLbConfig::new(server_id.clone(), 8, 2).expect("valid config")),
        steering: None,
        udp_send_buffer_bytes: None,
    };
    let (session_tx, mut session_rx) = tokio::sync::mpsc::channel(4);
    let (shutdown_tx, port) = spawn_server_instance(
        u64::MAX - 28,
        Arc::new(ServerMetrics::default()),
        &Limits::default(),
        &RateLimits::default(),
        "127.0.0.1",
        0,
        &Some(session_tx),
        &None,
        build_default_dev_resolver().expect("dev resolver"),
        crate::client::CongestionControlMode::Default,
        false,
        false,
        false,
        0,
        bind,
        3,
    )
    .expect("QUIC-LB server should start");
    let _shutdown = ShutdownOnDrop(Some(shutdown_tx));

    // Nothing in quinn's or wtransport's API hands back the CID the server
    // issued, so the wire is read directly: a UDP relay between client and
    // server keeps the first packet the server sends, whose long-header
    // Source Connection ID is exactly the CID under test.
    let (relay_port, first_server_packet) = spawn_capturing_relay(port).await;

    let client_cfg = crate::client::insecure_loopback_client_config().expect("client cfg");
    let endpoint = wtransport::Endpoint::client(client_cfg).expect("client endpoint");
    let _conn = tokio::time::timeout(
        Duration::from_secs(10),
        endpoint.connect(format!("https://127.0.0.1:{relay_port}/")),
    )
    .await
    .expect("handshake must not hang on CID generation")
    .expect("connect");
    let accepted = tokio::time::timeout(Duration::from_secs(5), session_rx.recv())
        .await
        .expect("accept timeout")
        .expect("session event");
    assert!(
        matches!(accepted, crate::SessionEvent::Accepted(_)),
        "the WebTransport session must establish over QUIC-LB CIDs"
    );

    let packet = first_server_packet
        .lock()
        .expect("relay capture")
        .clone()
        .expect("the server must have sent at least one packet");
    let cid = long_header_source_cid(&packet).expect("server's first packet is a long header");
    assert_eq!(
        cid.len(),
        11,
        "1 first octet + 2 server-ID octets + 8 nonce octets, got {cid:02x?}"
    );
    assert_eq!(crate::quic_lb::decode_config_rotation(&cid), Some(2));
    assert_eq!(
        crate::quic_lb::decode_server_id(&cid, server_id.len()),
        Some(server_id.as_slice()),
        "a balancer must read this instance's server ID out of the CID"
    );
}

/// Forwards UDP between one client and `server_port`, keeping a copy of the
/// first datagram the server sends. Returns the port clients should use and
/// the capture slot.
#[cfg(test)]
async fn spawn_capturing_relay(server_port: u16) -> (u16, Arc<std::sync::Mutex<Option<Vec<u8>>>>) {
    let socket = tokio::net::UdpSocket::bind("127.0.0.1:0")
        .await
        .expect("relay bind");
    let relay_port = socket.local_addr().expect("relay addr").port();
    let server_addr: std::net::SocketAddr = format!("127.0.0.1:{server_port}")
        .parse()
        .expect("server addr");
    let captured = Arc::new(std::sync::Mutex::new(None::<Vec<u8>>));
    let sink = Arc::clone(&captured);

    tokio::spawn(async move {
        let mut buf = vec![0u8; 2048];
        let mut client_addr: Option<std::net::SocketAddr> = None;
        loop {
            let Ok((n, from)) = socket.recv_from(&mut buf).await else {
                return;
            };
            if from == server_addr {
                {
                    let mut slot = sink.lock().expect("relay capture");
                    if slot.is_none() {
                        *slot = Some(buf[..n].to_vec());
                    }
                }
                if let Some(client) = client_addr {
                    let _ = socket.send_to(&buf[..n], client).await;
                }
            } else {
                client_addr = Some(from);
                let _ = socket.send_to(&buf[..n], server_addr).await;
            }
        }
    });

    (relay_port, captured)
}

/// Reads the Source Connection ID out of a QUIC long-header packet
/// (RFC 9000 §17.2): header byte, 4-octet version, then each CID prefixed
/// by its own length octet.
#[cfg(test)]
fn long_header_source_cid(packet: &[u8]) -> Option<Vec<u8>> {
    if packet.first()? & 0x80 == 0 {
        return None;
    }
    let dcid_len = *packet.get(5)? as usize;
    let scid_len_at = 6 + dcid_len;
    let scid_len = *packet.get(scid_len_at)? as usize;
    packet
        .get(scid_len_at + 1..scid_len_at + 1 + scid_len)
        .map(<[u8]>::to_vec)
}

#[cfg(unix)]
#[test]
fn second_instance_without_reuse_port_still_reports_addr_in_use() {
    let (first_tx, port) = spawn_server_instance(
        u64::MAX - 26,
        Arc::new(ServerMetrics::default()),
        &Limits::default(),
        &RateLimits::default(),
        "127.0.0.1",
        0,
        &None,
        &None,
        build_default_dev_resolver().expect("dev resolver"),
        crate::client::CongestionControlMode::Default,
        false,
        false,
        false,
        0,
        BindOptions {
            reuse_port: true,
            ..Default::default()
        },
        1,
    )
    .expect("reusePort server should start");
    let _first = ShutdownOnDrop(Some(first_tx));

    let err = spawn_server_instance(
        u64::MAX - 27,
        Arc::new(ServerMetrics::default()),
        &Limits::default(),
        &RateLimits::default(),
        "127.0.0.1",
        port,
        &None,
        &None,
        build_default_dev_resolver().expect("dev resolver"),
        crate::client::CongestionControlMode::Default,
        false,
        false,
        false,
        0,
        BindOptions::default(),
        1,
    )
    .expect_err("a plain bind must not join the reusePort group");
    assert!(is_addr_in_use_error(&err), "unexpected bind error: {err}");
}

#[cfg(not(unix))]
#[test]
fn unsupported_reuse_port_refuses_only_opted_in_binds() {
    let addr = "127.0.0.1:0".parse().expect("loopback");
    let err = super::bind_socket_with_options(addr, true, None).expect_err("unsupported reusePort");
    assert_eq!(err.kind(), std::io::ErrorKind::Unsupported);
    assert_eq!(
        err.to_string(),
        "reusePort requires SO_REUSEPORT, which this platform does not provide"
    );
    let socket = super::bind_socket_with_options(addr, false, None).expect("plain bind");
    assert_ne!(socket.local_addr().unwrap().port(), 0);
}

#[cfg(target_os = "linux")]
#[test]
fn receive_hint_respects_host_clamp_and_larger_defaults() {
    use super::receive_buffer_request;
    assert_eq!(receive_buffer_request(229376, 7500000), Some(4194304));
    assert_eq!(receive_buffer_request(212992, 212992), Some(212992));
    assert_eq!(receive_buffer_request(425984, 212992), None);
    assert_eq!(receive_buffer_request(8388609, usize::MAX), None);
    assert_eq!(receive_buffer_request(229376, 0), None);
}

#[cfg(target_os = "linux")]
#[test]
fn linux_plain_and_reuse_sockets_receive_the_effective_kernel_budget() {
    let max: usize = std::fs::read_to_string("/proc/sys/net/core/rmem_max")
        .expect("Linux receive limit")
        .trim()
        .parse()
        .unwrap();
    let default = socket2::Socket::from(std::net::UdpSocket::bind("127.0.0.1:0").unwrap())
        .recv_buffer_size()
        .unwrap();
    let expected = default.max(2 * max.min(4194304));
    for reuse in [false, true] {
        let socket =
            super::bind_socket_with_options("127.0.0.1:0".parse().unwrap(), reuse, None).unwrap();
        let actual = socket2::Socket::from(socket).recv_buffer_size().unwrap();
        eprintln!("reuse={reuse} default={default} max={max} effective={actual}");
        assert_eq!(actual, expected);
    }
}
