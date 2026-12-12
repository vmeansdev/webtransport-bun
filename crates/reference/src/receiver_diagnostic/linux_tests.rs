use super::*;
use std::os::fd::IntoRawFd;

fn pair() -> (Channel, UnixDatagram) {
    let (child, parent) = UnixDatagram::pair().unwrap();
    parent.set_nonblocking(true).unwrap();
    let channel = Channel::with_peer(
        child.into_raw_fd(),
        "a".repeat(64),
        false,
        unsafe { libc::getpid() },
        unsafe { libc::geteuid() },
    )
    .unwrap();
    (channel, parent)
}

fn assert_peer_closed(parent: &UnixDatagram) {
    // Another test can reuse the channel's descriptor number as soon as it closes.
    assert_eq!(
        parent
            .send(b"probe")
            .expect_err("channel socket still open")
            .kind(),
        io::ErrorKind::ConnectionRefused
    );
}

async fn ready(parent: &UnixDatagram) -> Vec<u8> {
    tokio::time::timeout(Duration::from_millis(500), async {
        let mut buffer = [0; MAX_ACK];
        loop {
            match parent.recv(&mut buffer) {
                Ok(n) => return buffer[..n].to_vec(),
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                    tokio::time::sleep(Duration::from_millis(1)).await
                }
                Err(e) => panic!("{e}"),
            }
        }
    })
    .await
    .unwrap()
}

#[test]
fn descriptor_flags_peer_validation_and_drop() {
    let (channel, parent) = pair();
    let fd = channel.socket.as_raw_fd();
    assert_ne!(
        unsafe { libc::fcntl(fd, libc::F_GETFD) } & libc::FD_CLOEXEC,
        0
    );
    assert_ne!(
        unsafe { libc::fcntl(fd, libc::F_GETFL) } & libc::O_NONBLOCK,
        0
    );
    drop(channel);
    assert_peer_closed(&parent);
    for (pid, uid) in [
        (unsafe { libc::getpid() } + 1, unsafe { libc::geteuid() }),
        (unsafe { libc::getpid() }, unsafe { libc::geteuid() } + 1),
    ] {
        let (child, _parent) = UnixDatagram::pair().unwrap();
        assert!(Channel::with_peer(child.into_raw_fd(), "a".repeat(64), false, pid, uid).is_err());
    }
    assert!(Channel::open(2, "a".repeat(64), false).is_err());
    assert!(Channel::open(i32::MAX, "a".repeat(64), false).is_err());
    let unconnected = UnixDatagram::unbound().unwrap();
    assert!(Channel::open(unconnected.into_raw_fd(), "a".repeat(64), false).is_err());
    let (stream, _peer) = std::os::unix::net::UnixStream::pair().unwrap();
    assert!(Channel::open(stream.into_raw_fd(), "a".repeat(64), false).is_err());
    let udp = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
    assert!(Channel::open(udp.into_raw_fd(), "a".repeat(64), false).is_err());
}

#[tokio::test]
async fn exact_ack_and_driver_boundaries_complete() {
    let (mut channel, parent) = pair();
    let addresses = ["0.0.0.0:30000".parse().unwrap()];
    let peer = async {
        let frame = ready(&parent).await;
        let mut ack = b"ARMED\n".to_vec();
        ack.extend(frame);
        parent.send(&ack).unwrap();
    };
    let (result, ()) = tokio::join!(channel.start(&addresses), peer);
    result.unwrap();
    for name in ["connect", "steady", "drain", "idle", "stop"] {
        assert_eq!(channel.boundary(name, || 42).unwrap(), 42);
        assert!(String::from_utf8(ready(&parent).await)
            .unwrap()
            .contains(&format!("\t{name}\t")));
    }
    channel.end().unwrap();
    assert!(String::from_utf8(ready(&parent).await)
        .unwrap()
        .contains("\tEND\t"));
    assert!(channel.end().is_err());
}

#[tokio::test]
async fn malformed_stale_oversized_and_duplicate_ack_fail() {
    for mode in 0..6 {
        let (mut channel, parent) = pair();
        let addresses = ["0.0.0.0:30000".parse().unwrap()];
        let peer = async {
            let frame = ready(&parent).await;
            let mut ack = b"ARMED\n".to_vec();
            ack.extend(frame);
            match mode {
                0 => ack[0] = b'X',
                1 => ack[20] = b'b',
                2 => ack.truncate(ack.len() - 1),
                3 => ack.resize(MAX_ACK + 1, b'x'),
                4 => {}
                _ => ack.clear(),
            }
            parent.send(&ack).unwrap();
            if mode == 4 {
                parent.send(&ack).unwrap();
            }
        };
        let (result, ()) = tokio::join!(channel.start(&addresses), peer);
        assert!(result.is_err(), "mode {mode}");
        assert!(!channel.armed);
    }
}

#[tokio::test]
async fn ack_timeout_and_cancel_are_bounded() {
    let (mut channel, _parent) = pair();
    let began = std::time::Instant::now();
    let result = tokio::time::timeout(
        Duration::from_secs(3),
        channel.start(&["0.0.0.0:30000".parse().unwrap()]),
    )
    .await
    .unwrap();
    assert_eq!(result.unwrap_err().kind(), io::ErrorKind::TimedOut);
    assert!(began.elapsed() >= Duration::from_millis(2000));
    assert!(!channel.armed);
    let (mut channel, parent) = pair();
    assert!(tokio::time::timeout(
        Duration::from_millis(5),
        channel.start(&["0.0.0.0:30000".parse().unwrap()])
    )
    .await
    .is_err());
    drop(channel);
    assert_peer_closed(&parent);
}

#[test]
fn closure_saturation_and_unexpected_control_fail_without_retry() {
    let (mut channel, parent) = pair();
    drop(parent);
    assert!(channel.send(b"test").is_err());
    assert!(channel.failed);
    let (mut channel, _parent) = pair();
    let began = std::time::Instant::now();
    let mut failed = false;
    for _ in 0..4096 {
        if channel.send(&[0; 16384]).is_err() {
            failed = true;
            break;
        }
    }
    assert!(failed && channel.failed);
    assert!(began.elapsed() < Duration::from_secs(1));
    let (mut channel, parent) = pair();
    parent.send(b"extra").unwrap();
    assert!(channel.no_control().is_err());
}
