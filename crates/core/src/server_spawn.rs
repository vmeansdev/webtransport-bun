//! Server instance spawn/bind helpers (excluded from risk-module coverage floors).
//! Floors target `server.rs` for TLS rotation and close-drain logic.

use std::sync::Arc;
use std::time::Duration;
use tokio::sync::watch;

use crate::limits::Limits;
use crate::rate_limit::RateLimits;
use crate::server_metrics::ServerMetrics;
use crate::{LogEvent, SessionEvent, SessionRequest};

mod topology;

pub use topology::EarlyData;
pub use topology::PortSharing;
pub(crate) use topology::SocketSharing;

/// Endpoint-construction options for one server instance: everything decided
/// once, at bind time, that the running server cannot change. The default
/// reproduces the plain `with_bind_address` path with quinn's own CIDs.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BindOptions {
    /// Whether the port is shared with sibling processes, and how the group
    /// is steered.
    pub sharing: PortSharing,
    /// Issue QUIC-LB connection IDs carrying this instance's server ID, so an
    /// L4 balancer can route by CID instead of by 4-tuple. `None` leaves
    /// quinn's default random 8-octet CIDs in place. Valid with or without a
    /// reuse-port group.
    pub quic_lb: Option<crate::quic_lb::QuicLbConfig>,
    /// Requested UDP send buffer bytes. `None` preserves the upstream bind
    /// path; `Some` is applied before bind and read back after bind.
    pub udp_send_buffer_bytes: Option<usize>,
}

/// Parses the server `host` into the address to bind. Only IP literals are
/// accepted (IPv6 brackets optional); anything else is an error rather than a
/// silent fallback, which used to bind `0.0.0.0` for any unparsable host.
pub(crate) fn parse_bind_addr(host: &str, port: u16) -> Result<std::net::SocketAddr, String> {
    let bare = host
        .strip_prefix('[')
        .and_then(|h| h.strip_suffix(']'))
        .unwrap_or(host);
    bare.parse::<std::net::IpAddr>()
        .map(|ip| std::net::SocketAddr::new(ip, port))
        .map_err(|_| {
            format!(
                "E_INVALID_ARGUMENT: host must be an IPv4 or IPv6 address, got \"{}\"",
                host
            )
        })
}

/// True for the IPv6 wildcard `::`, which this server binds dual-stack
/// (`IPV6_V6ONLY` off) on every platform, so IPv4 clients reach it too.
/// Windows defaults `IPV6_V6ONLY` on, so leaving it at the OS default would
/// make `::` mean IPv6-only there and dual-stack elsewhere.
pub(crate) fn binds_dual_stack(addr: &std::net::SocketAddr) -> bool {
    matches!(addr, std::net::SocketAddr::V6(v6) if v6.ip().is_unspecified())
}

// A Linux receive queue can overflow in one scheduler pause even when
// the application is draining continuously. SO_RCVBUF takes a byte request
// but getsockopt reports twice the clamped request, including kernel overhead.
#[cfg(target_os = "linux")]
fn receive_buffer_request(effective: usize, host_max: usize) -> Option<usize> {
    let request = host_max.min(4 * 1024 * 1024);
    (request * 2 > effective).then_some(request)
}

#[cfg(target_os = "linux")]
fn allow_receive_bursts(socket: &socket2::Socket) {
    // Missing procfs, restricted socket options and larger host defaults
    // must not prevent the original bind from succeeding.
    let Ok(current) = socket.recv_buffer_size() else {
        return;
    };
    let Some(max) = std::fs::read_to_string("/proc/sys/net/core/rmem_max")
        .ok()
        .and_then(|value| value.trim().parse().ok())
    else {
        return;
    };
    if let Some(request) = receive_buffer_request(current, max) {
        let _ = socket.set_recv_buffer_size(request);
    }
}

/// Builds the server UDP socket with optional reuse before binding.
///
/// This mirrors what the plain `with_bind_address` path does: the IPv6
/// wildcard is bound dual-stack (see [`binds_dual_stack`]) and every other
/// address leaves `IPV6_V6ONLY` at the OS default, because `with_bind_socket`
/// hands the socket straight through and skips the fork's own socket setup.
///
/// Nonblocking mode and GSO/GRO are deliberately not touched here: quinn-udp's
/// `UdpSocketState::new` configures both when the endpoint wraps the socket.
pub(crate) fn bind_socket_with_options(
    addr: std::net::SocketAddr,
    sharing: SocketSharing,
    udp_send_buffer_bytes: Option<usize>,
) -> std::io::Result<std::net::UdpSocket> {
    use socket2::{Domain, Protocol, Socket, Type};

    let domain = match addr {
        std::net::SocketAddr::V4(_) => Domain::IPV4,
        std::net::SocketAddr::V6(_) => Domain::IPV6,
    };
    let socket = Socket::new(domain, Type::DGRAM, Some(Protocol::UDP))?;
    #[cfg(target_os = "linux")]
    allow_receive_bursts(&socket);
    if binds_dual_stack(&addr) {
        socket.set_only_v6(false)?;
    }
    #[cfg(unix)]
    if sharing == SocketSharing::ReusePort {
        socket.set_reuse_port(true)?;
    }
    #[cfg(not(unix))]
    if sharing == SocketSharing::ReusePort {
        return Err(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            REUSE_PORT_UNSUPPORTED,
        ));
    }
    if let Some(requested) = udp_send_buffer_bytes {
        socket.set_send_buffer_size(requested)?;
    }
    socket.bind(&addr.into())?;
    if let Some(requested) = udp_send_buffer_bytes {
        validate_effective_send_buffer_floor(requested, socket.send_buffer_size()?)?;
    }
    Ok(std::net::UdpSocket::from(socket))
}

fn validate_effective_send_buffer_floor(requested: usize, effective: usize) -> std::io::Result<()> {
    if effective < requested {
        return Err(std::io::Error::other(format!(
            "effective UDP send buffer size {} is below requested {}",
            effective, requested
        )));
    }
    Ok(())
}

#[cfg(test)]
pub(crate) fn bind_reuse_port_socket(
    addr: std::net::SocketAddr,
) -> std::io::Result<std::net::UdpSocket> {
    bind_socket_with_options(addr, SocketSharing::ReusePort, None)
}

/// Rejection message for `reusePort` on platforms without `SO_REUSEPORT`.
pub(crate) const REUSE_PORT_UNSUPPORTED: &str =
    "reusePort requires SO_REUSEPORT, which this platform does not provide";

/// True when this build can honor `reusePort`.
pub(crate) const fn reuse_port_supported() -> bool {
    cfg!(unix)
}

pub(crate) fn map_startup_recv_timeout_error(err: std::sync::mpsc::RecvTimeoutError) -> String {
    match err {
        std::sync::mpsc::RecvTimeoutError::Timeout => "server startup timed out".to_string(),
        std::sync::mpsc::RecvTimeoutError::Disconnected => {
            "server startup channel disconnected".to_string()
        }
    }
}

/// Everything one server instance is started with.
pub struct ServerSpawn {
    pub engine: crate::engine::EngineRef,
    pub server_id: u64,
    pub metrics: Arc<ServerMetrics>,
    pub limits: Limits,
    pub rate_limits: RateLimits,
    pub host: String,
    pub port: u16,
    pub session_tx: Option<tokio::sync::mpsc::Sender<SessionEvent>>,
    /// Where each CONNECT goes to be accepted or rejected; `None` accepts
    /// every one the limits let through.
    pub request_tx: Option<tokio::sync::mpsc::Sender<SessionRequest>>,
    pub log_tx: Option<tokio::sync::mpsc::Sender<LogEvent>>,
    pub tls_resolver: Arc<crate::server_tls::LiveServerCertResolver>,
    pub congestion_control: crate::client::CongestionControlMode,
    pub debug: bool,
    pub early_data: EarlyData,
    pub qpack_max_table_capacity: u64,
    pub bind: BindOptions,
}

#[cfg(any(test, feature = "test-seams"))]
impl ServerSpawn {
    /// A loopback server on an ephemeral port with every option at its default.
    pub fn local(
        server_id: u64,
        metrics: Arc<ServerMetrics>,
        tls_resolver: Arc<crate::server_tls::LiveServerCertResolver>,
    ) -> Self {
        Self {
            engine: Arc::clone(crate::engine::for_tests()),
            server_id,
            metrics,
            limits: Limits::default(),
            rate_limits: RateLimits::default(),
            host: "127.0.0.1".to_string(),
            port: 0,
            session_tx: None,
            request_tx: None,
            log_tx: None,
            tls_resolver,
            congestion_control: crate::client::CongestionControlMode::Default,
            debug: false,
            early_data: EarlyData::Off,
            qpack_max_table_capacity: 0,
            bind: BindOptions::default(),
        }
    }
}

// Exception (E2): one `String` carries knob, bind, TLS, timeout and
// disconnect causes. No Rust caller branches on the cause; init.rs renders it
// into one napi reason whose leading code TypeScript reads, which a typed enum
// would render back to the same text. Expires with the first caller that must
// branch on the cause, for example a bind retry on EADDRINUSE.
pub fn spawn_server_instance(
    spawn: ServerSpawn,
) -> std::result::Result<(watch::Sender<()>, u16), String> {
    crate::udp_send_batch::validate_configured_output_mode()?;
    let (shutdown_tx, shutdown_rx) = watch::channel(());
    let (startup_tx, startup_rx) = std::sync::mpsc::channel::<std::result::Result<u16, String>>();

    spawn.engine.start_server_runtime().map_err(|e| e.detail)?;
    crate::spawn_wtransport_server(spawn, shutdown_rx, startup_tx);

    match startup_rx.recv_timeout(Duration::from_secs(5)) {
        Ok(Ok(bound_port)) => Ok((shutdown_tx, bound_port)),
        Ok(Err(msg)) => Err(msg),
        Err(err) => Err(map_startup_recv_timeout_error(err)),
    }
}

/// Sends shutdown when dropped so panic/early-return paths still stop the accept loop.
#[cfg(any(test, feature = "test-seams"))]
pub struct ShutdownOnDrop(pub Option<watch::Sender<()>>);

#[cfg(any(test, feature = "test-seams"))]
impl Drop for ShutdownOnDrop {
    fn drop(&mut self) {
        if let Some(tx) = self.0.take() {
            let _ = tx.send(());
        }
    }
}

#[cfg(test)]
#[path = "server_spawn_tests.rs"]
mod tests;
