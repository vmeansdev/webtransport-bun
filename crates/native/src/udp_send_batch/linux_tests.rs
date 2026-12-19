#![expect(
    unsafe_code,
    reason = "tests decode the control buffers the encoder built and inject errno through the libc slot; each block is one documented operation"
)]
use super::*;

// Walk a checked slice of the fixture's own storage. Never follow pointers or
// compute the next address from lengths returned by the encoder under test.
fn controls(transmit: OwnedTransmit) -> Vec<(libc::c_int, libc::c_int, Vec<u8>)> {
    let mut ctrl = Ctrl([0u8; CTRL_LEN]);
    // SAFETY: msghdr is plain C data; null pointers and zero lengths are valid.
    let mut hdr: libc::msghdr = unsafe { std::mem::zeroed() };
    let used = encode_ctrl(&transmit.as_transmit(), &mut ctrl, &mut hdr);
    assert_eq!(hdr.msg_control, ctrl.0.as_mut_ptr().cast());
    assert_eq!(
        hdr.msg_controllen as usize, used,
        "advertised ancillary span"
    );
    let mut bytes = &ctrl.0[..used];
    let mut entries = Vec::new();
    while !bytes.is_empty() {
        let header = &bytes[..std::mem::size_of::<libc::cmsghdr>()];
        // SAFETY: bounded above, initialized bytes, integer fields only.
        let msg = unsafe { header.as_ptr().cast::<libc::cmsghdr>().read_unaligned() };
        let size = match (msg.cmsg_level, msg.cmsg_type) {
            (libc::IPPROTO_IP, libc::IP_TOS) | (libc::IPPROTO_IPV6, libc::IPV6_TCLASS) => {
                size_of::<libc::c_int>()
            }
            (libc::SOL_UDP, libc::UDP_SEGMENT) => size_of::<u16>(),
            (libc::IPPROTO_IP, libc::IP_PKTINFO) => size_of::<libc::in_pktinfo>(),
            (libc::IPPROTO_IPV6, libc::IPV6_PKTINFO) => size_of::<libc::in6_pktinfo>(),
            other => panic!("unexpected ancillary kind {other:?}"),
        };
        // SAFETY: CMSG_LEN only computes a length from its argument.
        let len = unsafe { libc::CMSG_LEN(size as u32) } as usize;
        assert_eq!(msg.cmsg_len as usize, len, "ancillary payload length");
        entries.push((
            msg.cmsg_level,
            msg.cmsg_type,
            bytes[len - size..len].to_vec(),
        ));
        // SAFETY: CMSG_SPACE only computes a length from its argument.
        let space = unsafe { libc::CMSG_SPACE(size as u32) } as usize;
        bytes = &bytes[space..];
    }
    entries
}

#[test]
fn direct_control_messages_preserve_ipv4_ecn_and_source_pktinfo() {
    let kinds = controls(OwnedTransmit {
        destination: "127.0.0.1:4433".parse().unwrap(),
        ecn: Some(EcnCodepoint::Ect0),
        contents: vec![1; 48],
        segment_size: None,
        src_ip: Some("127.0.0.2".parse().unwrap()),
    });
    assert_eq!(
        kinds,
        vec![
            (libc::IPPROTO_IP, libc::IP_TOS, 2i32.to_ne_bytes().to_vec()),
            (
                libc::IPPROTO_IP,
                libc::IP_PKTINFO,
                vec![0, 0, 0, 0, 127, 0, 0, 2, 0, 0, 0, 0]
            ),
        ]
    );
}

#[test]
fn direct_control_messages_preserve_ipv6_ecn_and_source_pktinfo() {
    let kinds = controls(OwnedTransmit {
        destination: "[::1]:4433".parse().unwrap(),
        ecn: Some(EcnCodepoint::Ce),
        contents: vec![1; 48],
        segment_size: None,
        src_ip: Some("::1".parse().unwrap()),
    });
    assert_eq!(
        kinds,
        vec![
            (
                libc::IPPROTO_IPV6,
                libc::IPV6_TCLASS,
                3i32.to_ne_bytes().to_vec()
            ),
            (
                libc::IPPROTO_IPV6,
                libc::IPV6_PKTINFO,
                [std::net::Ipv6Addr::LOCALHOST.octets().as_slice(), &[0; 4]].concat()
            ),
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
    assert_eq!(
        controls(transmit),
        vec![
            (libc::IPPROTO_IP, libc::IP_TOS, 3i32.to_ne_bytes().to_vec()),
            (
                libc::SOL_UDP,
                libc::UDP_SEGMENT,
                1200u16.to_ne_bytes().to_vec()
            ),
            (
                libc::IPPROTO_IP,
                libc::IP_PKTINFO,
                vec![0, 0, 0, 0, 127, 0, 0, 2, 0, 0, 0, 0]
            ),
        ],
        "complete ECN GSO and source controls"
    );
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
    // SAFETY: `__errno_location` only returns this thread's errno slot.
    let slot = unsafe { libc::__errno_location() };
    // SAFETY: that slot is valid, aligned and owned by the calling thread.
    unsafe { *slot = code };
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

/// The kernel follows every header after all of them are built. Natively stale
/// pointers would still read back: this test is for Miri.
#[test]
fn every_batched_header_still_points_at_its_own_buffers() {
    let transmits: Vec<OwnedTransmit> = (1..=3u8)
        .map(|n| OwnedTransmit {
            destination: format!("127.0.0.{n}:4433").parse().unwrap(),
            ecn: Some(EcnCodepoint::Ect0),
            contents: vec![n; usize::from(n)],
            segment_size: None,
            src_ip: None,
        })
        .collect();
    let batched: Vec<&OwnedTransmit> = transmits.iter().collect();
    let names: Vec<_> = batched
        .iter()
        .map(|t| socket2::SockAddr::from(t.destination))
        .collect();
    let mut iovecs: Vec<_> = batched
        .iter()
        .map(|t| libc::iovec {
            iov_base: t.contents.as_ptr() as *mut libc::c_void,
            iov_len: t.contents.len(),
        })
        .collect();
    let mut ctrls: Vec<_> = batched.iter().map(|_| Ctrl([0u8; CTRL_LEN])).collect();
    let messages = build_messages(&batched, &names, &mut iovecs, &mut ctrls);
    assert_eq!(messages.len(), 3);
    for (message, transmit) in messages.iter().zip(&transmits) {
        let hdr = &message.msg_hdr;
        assert_eq!(hdr.msg_iovlen, 1);
        // SAFETY: the iovec is a live local that `messages` points into.
        let iovec = unsafe { *hdr.msg_iov };
        // SAFETY: the iovec describes the live `transmit.contents` bytes.
        let payload =
            unsafe { std::slice::from_raw_parts(iovec.iov_base.cast::<u8>(), iovec.iov_len) };
        assert_eq!(payload, transmit.contents);
        // SAFETY: the name is a live local sockaddr_in that `messages` points into.
        let name = unsafe { *hdr.msg_name.cast::<libc::sockaddr_in>() };
        assert_eq!(name.sin_addr.s_addr.to_ne_bytes()[3], transmit.contents[0]);
        // SAFETY: the control buffer is a live, 8-aligned local starting with a header.
        let cmsg = unsafe { *hdr.msg_control.cast::<libc::cmsghdr>() };
        assert_eq!(
            (cmsg.cmsg_level, cmsg.cmsg_type),
            (libc::IPPROTO_IP, libc::IP_TOS)
        );
    }
}
