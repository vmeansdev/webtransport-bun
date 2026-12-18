#![expect(
    unsafe_code,
    reason = "the tests read their own pid/euid and the channel's descriptor flags through libc, each block documented"
)]

use super::*;
use std::os::fd::IntoRawFd;

fn own_pid() -> libc::pid_t {
    // SAFETY: getpid has no preconditions and cannot fail.
    unsafe { libc::getpid() }
}

fn own_euid() -> libc::uid_t {
    // SAFETY: geteuid has no preconditions and cannot fail.
    unsafe { libc::geteuid() }
}

// Count calls at the socket boundary while retaining the real kernel result.
pub(super) struct CountedSocket {
    inner: UnixDatagram,
    attempts: usize,
}

impl CountedSocket {
    pub(super) fn new(inner: UnixDatagram) -> Self {
        Self { inner, attempts: 0 }
    }

    pub(super) fn send(&mut self, frame: &[u8]) -> io::Result<usize> {
        self.attempts += 1;
        self.inner.send(frame)
    }
}

impl std::ops::Deref for CountedSocket {
    type Target = UnixDatagram;

    fn deref(&self) -> &UnixDatagram {
        &self.inner
    }
}

fn pair() -> (Channel, UnixDatagram) {
    let (child, parent) = UnixDatagram::pair().unwrap();
    parent.set_nonblocking(true).unwrap();
    let channel = Channel::with_peer(
        child.into_raw_fd(),
        "a".repeat(64),
        false,
        own_pid(),
        own_euid(),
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
        let mut buffer = vec![0; MAX_ACK];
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
    let (child, parent) = UnixDatagram::pair().unwrap();
    // Rust creates close-on-exec sockets. Clear this bit to exercise its
    // installation by Channel rather than the standard library default.
    let fd = child.as_raw_fd();
    // SAFETY: `fd` is the open socket `child` still owns; F_SETFD only
    // changes its descriptor flags.
    assert_eq!(unsafe { libc::fcntl(fd, libc::F_SETFD, 0) }, 0);
    child.set_nonblocking(false).unwrap();
    let channel = Channel::with_peer(
        child.into_raw_fd(),
        "a".repeat(64),
        false,
        own_pid(),
        own_euid(),
    )
    .unwrap();
    let fd = channel.socket.as_raw_fd();
    // SAFETY: `fd` is the open socket `channel` owns; F_GETFD reads flags only.
    let descriptor = unsafe { libc::fcntl(fd, libc::F_GETFD) };
    // SAFETY: `fd` is the open socket `channel` owns; F_GETFL reads flags only.
    let status = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    assert!(descriptor >= 0 && status >= 0);
    assert_ne!(descriptor & libc::FD_CLOEXEC, 0);
    assert_ne!(status & libc::O_NONBLOCK, 0);
    drop(channel);
    assert_peer_closed(&parent);
    for (pid, uid) in [(own_pid() + 1, own_euid()), (own_pid(), own_euid() + 1)] {
        let (child, _parent) = UnixDatagram::pair().unwrap();
        assert!(Channel::with_peer(child.into_raw_fd(), "a".repeat(64), false, pid, uid).is_err());
    }
    assert!(Channel::open(2, "a".repeat(64), false).is_err());
    assert!(Channel::open(i32::MAX, "a".repeat(64), false).is_err());
    let reject_socket = |fd| {
        Channel::with_peer(fd, "a".repeat(64), false, own_pid(), own_euid())
            .err()
            .expect("invalid socket accepted")
    };
    let unconnected = UnixDatagram::unbound().unwrap();
    assert_eq!(
        reject_socket(unconnected.into_raw_fd()).kind(),
        io::ErrorKind::NotConnected
    );
    let (stream, _peer) = std::os::unix::net::UnixStream::pair().unwrap();
    assert!(
        reject_socket(stream.into_raw_fd())
            .to_string()
            .contains("requires AF_UNIX SOCK_DGRAM")
    );
    let udp = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
    udp.connect(udp.local_addr().unwrap()).unwrap();
    assert!(
        reject_socket(udp.into_raw_fd())
            .to_string()
            .contains("requires AF_UNIX SOCK_DGRAM")
    );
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
    let token = "a".repeat(64);
    let mut previous = 0;
    for (index, name) in ["connect", "steady", "drain", "idle", "stop"]
        .into_iter()
        .enumerate()
    {
        assert_eq!(channel.boundary(name, || 42).unwrap(), 42);
        let frame = String::from_utf8(ready(&parent).await).unwrap();
        let fields: Vec<_> = frame.strip_suffix('\n').unwrap().split('\t').collect();
        assert_eq!(fields.len(), 7);
        assert_eq!(&fields[..3], &["G6RD1", "PHASE", token.as_str()]);
        assert_eq!(fields[3], (index + 1).to_string());
        assert_eq!(fields[4], name);
        let before = fields[5].parse::<u64>().unwrap();
        let after = fields[6].parse::<u64>().unwrap();
        assert!(before > 0 && before >= previous && after >= before);
        previous = after;
    }
    channel.end().unwrap();
    let frame = String::from_utf8(ready(&parent).await).unwrap();
    let ns = frame
        .strip_prefix(&format!("G6RD1\tEND\t{token}\t6\t"))
        .unwrap()
        .strip_suffix('\n')
        .unwrap()
        .parse::<u64>()
        .unwrap();
    assert!(ns >= previous);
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
        assert_eq!(
            result.unwrap_err().kind(),
            io::ErrorKind::InvalidData,
            "mode {mode}"
        );
        assert!(channel.failed);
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
    assert!(
        tokio::time::timeout(
            Duration::from_millis(5),
            channel.start(&["0.0.0.0:30000".parse().unwrap()])
        )
        .await
        .is_err()
    );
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
    let mut accepted = 0;
    let frame = [0; 16384];
    loop {
        assert!(accepted < 4096, "socket never saturated");
        match channel.send(&frame) {
            Ok(()) => accepted += 1,
            Err(error) => {
                assert_eq!(error.kind(), io::ErrorKind::WouldBlock);
                break;
            }
        }
    }
    assert!(accepted > 0);
    assert!(channel.failed);
    assert_eq!(channel.socket.attempts, accepted + 1);
    assert!(channel.send(b"after saturation").is_err());
    assert_eq!(channel.socket.attempts, accepted + 1);
    assert!(began.elapsed() < Duration::from_secs(1));
    let (mut channel, parent) = pair();
    parent.send(b"extra").unwrap();
    assert!(channel.no_control().is_err());
    assert!(channel.failed);
    assert!(channel.send(b"after failure").is_err());
}
