use super::*;

fn control_kinds(transmit: OwnedTransmit) -> Vec<(libc::c_int, libc::c_int)> {
    let mut ctrl = Ctrl([0u8; CTRL_LEN]);
    let mut hdr: libc::msghdr = unsafe { std::mem::zeroed() };
    encode_ctrl(&transmit, &mut ctrl, &mut hdr);
    let mut kinds = Vec::new();
    let mut cmsg = unsafe { libc::CMSG_FIRSTHDR(&hdr) };
    while !cmsg.is_null() {
        kinds.push(unsafe { ((*cmsg).cmsg_level, (*cmsg).cmsg_type) });
        cmsg = unsafe { libc::CMSG_NXTHDR(&hdr, cmsg) };
    }
    kinds
}

#[test]
fn direct_control_messages_preserve_ipv4_ecn_and_source_pktinfo() {
    let kinds = control_kinds(OwnedTransmit {
        destination: "127.0.0.1:4433".parse().unwrap(),
        ecn: Some(EcnCodepoint::Ect0),
        contents: vec![1; 48],
        segment_size: None,
        src_ip: Some("127.0.0.2".parse().unwrap()),
    });
    assert_eq!(
        kinds,
        vec![
            (libc::IPPROTO_IP, libc::IP_TOS),
            (libc::IPPROTO_IP, libc::IP_PKTINFO),
        ]
    );
}

#[test]
fn direct_control_messages_preserve_ipv6_ecn_and_source_pktinfo() {
    let kinds = control_kinds(OwnedTransmit {
        destination: "[::1]:4433".parse().unwrap(),
        ecn: Some(EcnCodepoint::Ce),
        contents: vec![1; 48],
        segment_size: None,
        src_ip: Some("::1".parse().unwrap()),
    });
    assert_eq!(
        kinds,
        vec![
            (libc::IPPROTO_IPV6, libc::IPV6_TCLASS),
            (libc::IPPROTO_IPV6, libc::IPV6_PKTINFO),
        ]
    );
}

#[test]
fn linux_encoder_preserves_gso_size_ecn_and_source_values() {
    let transmit = OwnedTransmit {
        destination: "127.0.0.1:4433".parse().unwrap(),
        ecn: Some(EcnCodepoint::Ce),
        contents: vec![1; 2400],
        segment_size: Some(1200),
        src_ip: Some("127.0.0.2".parse().unwrap()),
    };
    let mut ctrl = Ctrl([0u8; CTRL_LEN]);
    let mut hdr: libc::msghdr = unsafe { std::mem::zeroed() };
    let used = encode_ctrl(&transmit, &mut ctrl, &mut hdr);
    assert!(used <= CTRL_LEN);
    unsafe {
        let ecn = libc::CMSG_FIRSTHDR(&hdr);
        assert_eq!((*ecn).cmsg_type, libc::IP_TOS);
        assert_eq!(
            std::ptr::read_unaligned(libc::CMSG_DATA(ecn) as *const libc::c_int),
            3
        );
        let gso = libc::CMSG_NXTHDR(&hdr, ecn);
        assert_eq!((*gso).cmsg_type, libc::UDP_SEGMENT);
        assert_eq!(
            std::ptr::read_unaligned(libc::CMSG_DATA(gso) as *const u16),
            1200
        );
        let source = libc::CMSG_NXTHDR(&hdr, gso);
        assert_eq!((*source).cmsg_type, libc::IP_PKTINFO);
        let info = std::ptr::read_unaligned(libc::CMSG_DATA(source) as *const libc::in_pktinfo);
        assert_eq!(info.ipi_spec_dst.s_addr.to_ne_bytes(), [127, 0, 0, 2]);
        assert!(libc::CMSG_NXTHDR(&hdr, source).is_null());
    }
}

#[test]
fn linux_sendmmsg_and_segmented_fallback_reach_loopback_without_duplication() {
    let receiver = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
    receiver
        .set_read_timeout(Some(Duration::from_secs(1)))
        .unwrap();
    let sender = std::net::UdpSocket::bind("0.0.0.0:0").unwrap();
    sender.set_nonblocking(true).unwrap();
    let state = wtransport::quinn::udp::UdpSocketState::new((&sender).into()).unwrap();
    let control = Backpressure::default();
    let mut transmit = OwnedTransmit {
        destination: receiver.local_addr().unwrap(),
        ecn: Some(EcnCodepoint::Ect0),
        contents: vec![0, 1],
        segment_size: None,
        src_ip: Some("127.0.0.2".parse().unwrap()),
    };
    let first = QueuedTransmit::new(&transmit.as_transmit(), None);
    transmit.contents = vec![7, 8];
    let pending = vec![first, QueuedTransmit::new(&transmit.as_transmit(), None)];
    flush(&sender, &state, &pending, &control).unwrap();
    transmit.contents = vec![2, 3, 4, 5, 6];
    transmit.segment_size = Some(2);
    send_one_fallback(&sender, &state, &transmit, &control).unwrap();
    let mut buf = [0; 32];
    for expected in [&[0, 1][..], &[7, 8], &[2, 3], &[4, 5], &[6]] {
        let (length, source) = receiver.recv_from(&mut buf).unwrap();
        assert_eq!(&buf[..length], expected);
        assert_eq!(source.ip(), transmit.src_ip.unwrap());
    }
    receiver.set_nonblocking(true).unwrap();
    assert_eq!(
        receiver.recv(&mut buf).unwrap_err().kind(),
        io::ErrorKind::WouldBlock
    );
}

#[test]
fn linux_writable_wait_checks_shutdown_and_bounds_false_ready_retries() {
    let socket = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
    socket.set_nonblocking(true).unwrap();
    let control = Backpressure::default();
    let started = Instant::now();
    wait_writable(&socket, &control).unwrap();
    assert!(started.elapsed() >= Duration::from_millis(1));
    control.fail(io::ErrorKind::ConnectionAborted.into());
    let started = Instant::now();
    assert_eq!(
        wait_writable(&socket, &control).unwrap_err().kind(),
        io::ErrorKind::ConnectionAborted
    );
    assert!(started.elapsed() < Duration::from_secs(1));
}

#[test]
fn linux_hard_fallback_error_is_not_converted_to_success() {
    let socket = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
    socket.set_nonblocking(true).unwrap();
    let state = wtransport::quinn::udp::UdpSocketState::new((&socket).into()).unwrap();
    let transmit = OwnedTransmit {
        destination: "[::1]:4433".parse().unwrap(),
        ecn: None,
        contents: vec![1],
        segment_size: None,
        src_ip: None,
    };
    assert!(send_one_fallback(&socket, &state, &transmit, &Backpressure::default()).is_err());
}

#[test]
fn priority_send_preserves_kernel_failure_and_one_datagram_success() {
    let receiver = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
    receiver
        .set_read_timeout(Some(Duration::from_secs(1)))
        .unwrap();
    let socket = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
    socket.set_nonblocking(true).unwrap();
    let mut transmit = OwnedTransmit {
        destination: receiver.local_addr().unwrap(),
        ecn: None,
        contents: vec![3, 4],
        segment_size: None,
        src_ip: None,
    };
    assert!(matches!(
        try_send_priority(&socket, &transmit.as_transmit()),
        PrioritySend::Sent
    ));
    let mut bytes = [0; 3];
    let len = receiver.recv(&mut bytes).unwrap();
    assert_eq!(&bytes[..len], &[3, 4]);
    transmit.destination = "[::1]:4433".parse().unwrap();
    assert!(
        matches!(try_send_priority(&socket, &transmit.as_transmit()),PrioritySend::Error(e) if e.raw_os_error().is_some())
    );
}

// Script only the current test thread. Other loopback sockets always use the kernel.
thread_local! {
    static CONGESTED: std::cell::Cell<u8> = const { std::cell::Cell::new(0) };
    static INTERRUPT: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static POLL_LIMIT: std::cell::Cell<Option<usize>> = const { std::cell::Cell::new(None) };
}

fn syscall_error(code: libc::c_int) -> libc::c_int {
    // SAFETY: Linux exposes a writable errno slot local to this calling thread.
    unsafe {
        *libc::__errno_location() = code;
    }
    -1
}

pub(super) fn send_or_block(send: impl FnOnce() -> libc::c_int) -> libc::c_int {
    let count = CONGESTED.get();
    if count == 0 {
        return send();
    }
    CONGESTED.set(count - 1);
    syscall_error(libc::EAGAIN)
}

pub(super) fn poll_or_interrupt(poll: impl FnOnce() -> libc::c_int) -> libc::c_int {
    if let Some(left) = POLL_LIMIT.get() {
        assert!(left > 0, "writable readiness ignored");
        POLL_LIMIT.set(Some(left - 1));
    }
    if INTERRUPT.replace(false) {
        return syscall_error(libc::EINTR);
    }
    poll()
}

#[test]
fn retry_after_two_blocked_sends_and_interrupted_poll_records_one_interval() {
    let receiver = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
    receiver
        .set_read_timeout(Some(Duration::from_secs(1)))
        .unwrap();
    let socket = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
    socket.set_nonblocking(true).unwrap();
    let state = wtransport::quinn::udp::UdpSocketState::new((&socket).into()).unwrap();
    let diagnostics = Component::test_armed("udp-socket");
    let control = Backpressure {
        diagnostics: Some(Arc::clone(&diagnostics)),
        ..Backpressure::default()
    };
    let transmit = Transmit {
        destination: receiver.local_addr().unwrap(),
        ecn: None,
        contents: &[8],
        segment_size: None,
        src_ip: None,
    };
    CONGESTED.set(2);
    INTERRUPT.set(true);
    POLL_LIMIT.set(Some(4));
    flush(
        &socket,
        &state,
        &[QueuedTransmit::new(&transmit, None)],
        &control,
    )
    .unwrap();
    assert_eq!(POLL_LIMIT.get(), Some(1));
    assert_eq!(
        diagnostics.test_snapshot()["phases"][0]["intervals"][3]["histogram"]["count"],
        1
    );
    let mut buf = [0; 2];
    let len = receiver.recv(&mut buf).unwrap();
    assert_eq!(&buf[..len], &[8]);
}
