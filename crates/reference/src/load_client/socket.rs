use wtransport::ClientConfig;

pub(super) fn client_config() -> ClientConfig {
    let builder = ClientConfig::builder();
    #[cfg(target_os = "linux")]
    let builder = if let Some(socket) = feedback_socket() {
        builder.with_bind_socket(socket)
    } else {
        builder.with_bind_default()
    };
    #[cfg(not(target_os = "linux"))]
    let builder = builder.with_bind_default();
    builder.with_no_cert_validation().build()
}

// One client endpoint receives ACKs for every session. A small UDP queue
// loses feedback during scheduling pauses and stalls unrelated connections.
#[cfg(target_os = "linux")]
pub(super) fn feedback_socket() -> Option<std::net::UdpSocket> {
    use socket2::{Domain, Socket, Type};
    let socket = Socket::new(Domain::IPV6, Type::DGRAM, None).ok()?;
    socket.set_only_v6(false).ok()?;
    let max: usize = std::fs::read_to_string("/proc/sys/net/core/rmem_max")
        .ok()?
        .trim()
        .parse()
        .ok()?;
    let request = max.min(4 * 1024 * 1024);
    if request * 2 > socket.recv_buffer_size().ok()? {
        socket.set_recv_buffer_size(request).ok()?;
    }
    socket
        .bind(&std::net::SocketAddr::from(([0u16; 8], 0)).into())
        .ok()?;
    Some(socket.into())
}
