use super::*;
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize};
use std::time::Duration;
use tokio::net::UdpSocket;
use tokio::time::{sleep, timeout};
use wtransport::{Connection, Endpoint, Identity, ServerConfig};

/// Loses datagrams on demand between one client and the server.
#[derive(Default)]
struct Link {
    lose_to_server: AtomicBool,
    lose_to_client: AtomicBool,
    lost_to_server: AtomicUsize,
}

struct Path {
    link: Arc<Link>,
    conn: Connection,
    peer: Connection,
    relay: tokio::task::JoinHandle<()>,
}

impl Drop for Path {
    fn drop(&mut self) {
        self.relay.abort();
    }
}

async fn relay(front: UdpSocket, server: SocketAddr, link: Arc<Link>) {
    let back = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let mut client = None;
    let (mut up, mut down) = (vec![0u8; 65536], vec![0u8; 65536]);
    loop {
        tokio::select! {
            Ok((n, from)) = front.recv_from(&mut up) => {
                client = Some(from);
                if link.lose_to_server.load(Ordering::SeqCst) {
                    link.lost_to_server.fetch_add(1, Ordering::SeqCst);
                } else {
                    let _ = back.send_to(&up[..n], server).await;
                }
            }
            Ok((n, _)) = back.recv_from(&mut down) => {
                if let Some(client) = client
                    && !link.lose_to_client.load(Ordering::SeqCst)
                {
                    let _ = front.send_to(&down[..n], client).await;
                }
            }
        }
    }
}

async fn path() -> Path {
    let server = Endpoint::server(
        ServerConfig::builder()
            .with_bind_address("127.0.0.1:0".parse().unwrap())
            .with_identity(Identity::self_signed(["localhost"]).unwrap())
            .build(),
    )
    .unwrap();
    let front = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let url = format!("https://{}", front.local_addr().unwrap());
    let link = Arc::new(Link::default());
    let relay = tokio::spawn(relay(front, server.local_addr().unwrap(), link.clone()));
    let client = Endpoint::client(crate::socket::client_config()).unwrap();
    let (conn, peer) = timeout(Duration::from_secs(5), async {
        tokio::join!(client.connect(&url), async {
            server.accept().await.await.unwrap().accept().await.unwrap()
        })
    })
    .await
    .expect("connect through the relay");
    let path = Path {
        link,
        conn: conn.unwrap(),
        peer,
        relay,
    };
    // Let handshake traffic settle so only the close is exposed to loss.
    sleep(Duration::from_millis(200)).await;
    path
}

fn counts(closes: &CloseOutcomes) -> [u64; 4] {
    [
        &closes.confirmed,
        &closes.already_closed,
        &closes.other_peer_close,
        &closes.unobserved,
    ]
    .map(|counter| counter.load(Ordering::Relaxed))
}

async fn close(path: &Path) -> (bool, [u64; 4]) {
    let closes = CloseOutcomes::default();
    let finished = timeout(Duration::from_secs(8), closes.close(&path.conn))
        .await
        .expect("a close is bounded");
    (finished, counts(&closes))
}

/// How `conn` reads a connection the peer ended with `code` and `reason`.
async fn peer_ended(code: u32, reason: &[u8]) -> wtransport::error::ConnectionError {
    let path = path().await;
    path.peer.close(code.into(), reason);
    timeout(Duration::from_secs(3), path.conn.closed())
        .await
        .expect("the peer close arrives")
}

#[tokio::test]
async fn only_an_empty_h3_no_error_close_confirms() {
    let answered = peer_ended(0x100, b"").await;
    assert_eq!(classify(false, Some(&answered)), CloseOutcome::Confirmed);
    assert_eq!(classify(true, Some(&answered)), CloseOutcome::AlreadyClosed);
    for (code, reason) in [(0x100, &b"other"[..]), (3993, b""), (0, b"")] {
        let ended = peer_ended(code, reason).await;
        assert_eq!(classify(false, Some(&ended)), CloseOutcome::OtherPeerClose);
    }
    for ended in [ConnectionError::LocallyClosed, ConnectionError::TimedOut] {
        assert_eq!(classify(false, Some(&ended)), CloseOutcome::Unobserved);
    }
    assert_eq!(classify(false, None), CloseOutcome::Unobserved);
}

#[tokio::test]
async fn an_answered_close_finishes_promptly_and_counts_once() {
    let path = path().await;
    let started = std::time::Instant::now();
    let (finished, counts) = close(&path).await;
    assert!(finished && started.elapsed() < Duration::from_millis(900));
    // The transport task may hide the answer, see the module comment.
    assert_eq!(counts[0] + counts[3], 1, "{counts:?}");
    assert_eq!(counts[1] + counts[2], 0, "{counts:?}");
}

#[tokio::test]
async fn a_lost_first_close_flight_still_ends_the_server_session() {
    let path = path().await;
    path.link.lose_to_server.store(true, Ordering::SeqCst);
    let ((finished, _), ()) = tokio::join!(close(&path), async {
        while path.link.lost_to_server.load(Ordering::SeqCst) == 0 {
            sleep(Duration::from_millis(1)).await;
        }
        sleep(Duration::from_millis(20)).await;
        path.link.lose_to_server.store(false, Ordering::SeqCst);
        timeout(Duration::from_secs(3), path.peer.closed())
            .await
            .expect("the server learns about the close although its first flight was lost");
    });
    assert!(finished);
}

#[tokio::test]
async fn a_lost_server_reply_is_unobserved_although_the_server_session_ended() {
    let path = path().await;
    path.link.lose_to_client.store(true, Ordering::SeqCst);
    let ((_, counts), ()) = tokio::join!(close(&path), async {
        timeout(Duration::from_secs(3), path.peer.closed())
            .await
            .expect("the server read the close");
    });
    assert_eq!(counts, [0, 0, 0, 1]);
}

#[tokio::test]
async fn an_unreachable_server_is_unobserved_and_bounded() {
    let path = path().await;
    path.link.lose_to_server.store(true, Ordering::SeqCst);
    path.link.lose_to_client.store(true, Ordering::SeqCst);
    assert_eq!(close(&path).await.1, [0, 0, 0, 1]);
}

#[tokio::test]
async fn a_racing_server_close_is_not_a_confirmation() {
    let path = path().await;
    path.link.lose_to_server.store(true, Ordering::SeqCst);
    let ((_, counts), ()) = tokio::join!(close(&path), async {
        while path.link.lost_to_server.load(Ordering::SeqCst) == 0 {
            sleep(Duration::from_millis(1)).await;
        }
        path.peer.close(3993u32.into(), b"server closing");
    });
    assert_eq!(counts[2] + counts[3], 1, "{counts:?}");
    assert_eq!(counts[0] + counts[1], 0, "{counts:?}");
}

#[tokio::test]
async fn a_session_closed_before_the_drain_is_already_closed() {
    let path = path().await;
    path.peer.close(3993u32.into(), b"server closing");
    timeout(Duration::from_secs(3), path.conn.closed())
        .await
        .expect("the peer close arrives");
    assert_eq!(close(&path).await, (true, [0, 1, 0, 0]));
}

#[test]
fn outcomes_go_to_one_file_per_process_and_a_failed_write_is_silent() {
    let dir = std::env::temp_dir().join(format!("wt-close-outcomes-{}", std::process::id()));
    let mut closes = CloseOutcomes {
        dir: Some(dir.clone()),
        ..Default::default()
    };
    closes.record(CloseOutcome::Confirmed);
    closes.record(CloseOutcome::Unobserved);
    closes.write();
    assert!(!dir.exists(), "a missing directory is not created");
    std::fs::create_dir(&dir).unwrap();
    closes.write();
    let file = dir.join(format!("closes-{}.json", std::process::id()));
    assert_eq!(
        std::fs::read_to_string(file).unwrap(),
        r#"{"confirmed":1,"alreadyClosed":0,"otherPeerClose":0,"unobserved":1}"#
    );
    std::fs::remove_dir_all(&dir).unwrap();
    closes.dir = None;
    closes.write();
    assert!(!dir.exists());
}
