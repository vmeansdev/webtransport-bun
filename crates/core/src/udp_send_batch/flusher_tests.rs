use super::*;

#[test]
fn fallback_finishes_its_blocked_interval_only_after_success() {
    let receiver = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
    receiver
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    let socket = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
    socket.set_nonblocking(true).unwrap();
    let state = wtransport::quinn::udp::UdpSocketState::new((&socket).into()).unwrap();
    let diagnostics = Component::test_armed("udp-socket");
    let control = Backpressure {
        diagnostics: Some(Arc::clone(&diagnostics)),
        ..Backpressure::default()
    };
    let packet = OwnedTransmit {
        destination: receiver.local_addr().unwrap(),
        ecn: None,
        contents: vec![0x42],
        segment_size: None,
        src_ip: None,
    };
    BLOCK_NEXT_FALLBACK.set(true);
    send_one_fallback(&socket, &state, &packet, &control).unwrap();
    assert!(!BLOCK_NEXT_FALLBACK.get());
    let mut buffer = [0; 2];
    let len = receiver.recv(&mut buffer).unwrap();
    assert_eq!(&buffer[..len], &[0x42]);
    assert_eq!(
        diagnostics.test_snapshot()["phases"][0]["intervals"][3]["histogram"]["count"],
        1
    );
}
