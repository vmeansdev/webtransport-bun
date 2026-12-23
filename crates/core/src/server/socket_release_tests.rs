//! Real servers and clients: a closed server releases the UDP socket in bound,
//! and no peer loses its close code to that bound.

use super::{CloseDrainTiming, ENDPOINT_LINGER, SOCKET_HELD_LOG, wait_for_server_drain};
use crate::server_metrics::ServerMetrics;
use crate::server_spawn::{ServerSpawn, spawn_server_instance};
use crate::{SERVER_CLOSING_CLOSE_CODE, SERVER_CLOSING_CLOSE_REASON, SessionEvent};
use std::collections::HashMap;
use std::collections::hash_map::Entry;
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use tokio::sync::mpsc;
use tokio::time::Instant;
use wtransport::error::ConnectionError;

type ClientEndpoint = wtransport::Endpoint<wtransport::endpoint::endpoint_side::Client>;

const TIMING: CloseDrainTiming = CloseDrainTiming::production();
const BOUND: Duration = Duration::from_secs(20);
/// Scheduling slack on top of a bound under test.
const SLACK: Duration = Duration::from_millis(400);

struct Server {
    id: u64,
    port: u16,
    metrics: Arc<ServerMetrics>,
    shutdown: tokio::sync::watch::Sender<()>,
    events: mpsc::Receiver<SessionEvent>,
}

impl Server {
    fn start(id: u64) -> Self {
        let metrics = Arc::new(ServerMetrics::default());
        let (session_tx, events) = mpsc::channel(1024);
        let (shutdown, port) = spawn_server_instance(ServerSpawn {
            engine: std::sync::Arc::clone(crate::engine::for_tests()),
            session_tx: Some(session_tx),
            rate_limits: crate::rate_limit::RateLimits {
                handshakes_burst_per_ip: 1024,
                handshakes_burst_per_prefix: 1024,
                handshakes_per_sec: 1024.0,
                handshakes_burst: 1024.0,
                ..Default::default()
            },
            ..ServerSpawn::local(
                id,
                Arc::clone(&metrics),
                crate::server_tls::build_default_dev_resolver().expect("dev resolver"),
            )
        })
        .expect("server starts");
        Self {
            id,
            port,
            metrics,
            shutdown,
            events,
        }
    }

    async fn accepted(&mut self) -> String {
        match tokio::time::timeout(BOUND, self.events.recv()).await {
            Ok(Some(SessionEvent::Accepted(session))) => session.id,
            other => panic!("expected an accepted session, got {other:?}"),
        }
    }

    /// The first step of `ServerHandle::close()`.
    fn begin_close(&self) {
        self.shutdown.send(()).expect("the accept loop listens");
        crate::session_registry::for_tests().close_all_for_owner(
            self.id,
            SERVER_CLOSING_CLOSE_CODE,
            SERVER_CLOSING_CLOSE_REASON.as_bytes(),
        );
    }

    async fn until_idle(&self) {
        until("the closed server goes idle", BOUND, || {
            self.metrics.accept_tasks_active.load(Ordering::SeqCst) == 0
                && self.metrics.session_tasks_active.load(Ordering::SeqCst) == 0
                && self.metrics.stream_tasks_active.load(Ordering::SeqCst) == 0
                && self.metrics.sessions_active.load(Ordering::SeqCst) == 0
                && crate::engine::for_tests().tasks.server_task_count(self.id) == 0
        })
        .await;
    }

    /// Drains with `timing`; returns how long it took and what it logged.
    async fn drain(&self, timing: CloseDrainTiming) -> (Duration, Vec<String>) {
        let (log_tx, mut log_rx) = mpsc::channel(8);
        let started = Instant::now();
        let failed = wait_for_server_drain(
            crate::engine::for_tests(),
            &self.metrics,
            self.id,
            timing,
            &Some(log_tx),
        )
        .await;
        let took = started.elapsed();
        assert_eq!(failed, None);
        let mut notes = Vec::new();
        while let Ok(event) = log_rx.try_recv() {
            notes.push(event.msg);
        }
        (took, notes)
    }

    fn released(&self) -> bool {
        self.metrics.udp_socket.released()
    }

    /// Call it once the drain has armed the cut.
    async fn released_by_the_linger(&self) {
        until("the socket is released", ENDPOINT_LINGER + SLACK, || {
            self.released()
        })
        .await;
    }

    fn close_counters(&self) -> [u64; 3] {
        [
            &self.metrics.sessions_closed_by_idle,
            &self.metrics.sessions_closed_by_reap,
            &self.metrics.sessions_closed_other,
        ]
        .map(|counter| counter.load(Ordering::SeqCst))
    }
}

async fn until(what: &str, bound: Duration, mut done: impl FnMut() -> bool) {
    tokio::time::timeout(bound, async {
        while !done() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("within {bound:?}: {what}"));
}

/// A connected session; the endpoint has to outlive it.
struct Peer {
    conn: wtransport::Connection,
    _endpoint: ClientEndpoint,
}

impl Peer {
    async fn connect(port: u16) -> Self {
        let config = crate::client::insecure_loopback_client_config().expect("client config");
        let endpoint = wtransport::Endpoint::client(config).expect("client endpoint");
        let conn = tokio::time::timeout(
            BOUND,
            endpoint.connect(format!("https://127.0.0.1:{port}/")),
        )
        .await
        .expect("connect in time")
        .expect("connect");
        Self {
            conn,
            _endpoint: endpoint,
        }
    }

    async fn connect_many(port: u16, count: usize) -> Vec<Self> {
        let dials: Vec<_> = (0..count)
            .map(|_| tokio::spawn(Self::connect(port)))
            .collect();
        let mut peers = Vec::with_capacity(count);
        for dial in dials {
            peers.push(dial.await.expect("dial"));
        }
        peers
    }

    /// The application close code this peer got from the server, if any.
    async fn close_code(&self) -> Option<u64> {
        match tokio::time::timeout(Duration::from_secs(4), self.conn.closed()).await {
            Ok(ConnectionError::ApplicationClosed(close)) => Some(close.code().into_inner()),
            _ => None,
        }
    }
}

async fn assert_every_peer_sees_the_close(peers: &[Peer]) {
    let mut informed = 0;
    for peer in peers {
        if peer.close_code().await == Some(u64::from(SERVER_CLOSING_CLOSE_CODE)) {
            informed += 1;
        }
    }
    assert_eq!(
        informed,
        peers.len(),
        "peers that saw {SERVER_CLOSING_CLOSE_CODE}"
    );
}

/// A UDP path with a one-way delay. While `muted`, nothing the server sends
/// comes through; while `answers_lost`, nothing the peers send does.
struct Relay {
    port: u16,
    muted: Arc<AtomicBool>,
    answers_lost: Arc<AtomicBool>,
}

type Queue = mpsc::UnboundedSender<(Instant, Vec<u8>)>;

impl Relay {
    async fn start(server_port: u16, delay: Duration) -> Self {
        let front = Arc::new(
            tokio::net::UdpSocket::bind("127.0.0.1:0")
                .await
                .expect("relay bind"),
        );
        let port = front.local_addr().expect("relay address").port();
        let server = SocketAddr::from(([127, 0, 0, 1], server_port));
        let muted = Arc::new(AtomicBool::new(false));
        let mute = Arc::clone(&muted);
        let answers_lost = Arc::new(AtomicBool::new(false));
        let lose_answers = Arc::clone(&answers_lost);
        tokio::spawn(async move {
            let mut clients: HashMap<SocketAddr, Queue> = HashMap::new();
            let mut buf = vec![0u8; 65_536];
            loop {
                let Ok((n, from)) = front.recv_from(&mut buf).await else {
                    return;
                };
                let up = match clients.entry(from) {
                    Entry::Occupied(known) => known.into_mut(),
                    Entry::Vacant(new) => {
                        let back = tokio::net::UdpSocket::bind("127.0.0.1:0").await;
                        let back = Arc::new(back.expect("relay bind"));
                        let down = forward(Arc::clone(&front), from, Arc::clone(&mute));
                        tokio::spawn(delay_all(Arc::clone(&back), down, delay));
                        new.insert(forward(back, server, Arc::clone(&lose_answers)))
                    }
                };
                let _ = up.send((Instant::now() + delay, buf[..n].to_vec()));
            }
        });
        Self {
            port,
            muted,
            answers_lost,
        }
    }
}

async fn delay_all(socket: Arc<tokio::net::UdpSocket>, to: Queue, delay: Duration) {
    let mut buf = vec![0u8; 65_536];
    while let Ok((n, _)) = socket.recv_from(&mut buf).await {
        if to
            .send((Instant::now() + delay, buf[..n].to_vec()))
            .is_err()
        {
            return;
        }
    }
}

fn forward(socket: Arc<tokio::net::UdpSocket>, to: SocketAddr, muted: Arc<AtomicBool>) -> Queue {
    let (tx, mut rx) = mpsc::unbounded_channel::<(Instant, Vec<u8>)>();
    tokio::spawn(async move {
        while let Some((due, datagram)) = rx.recv().await {
            tokio::time::sleep_until(due).await;
            if !muted.load(Ordering::SeqCst) {
                let _ = socket.send_to(&datagram, to).await;
            }
        }
    });
    tx
}

/// Reruns the calling test alone in a child for each socket mode. The modes
/// are read once per process, and a process spawned by a sibling test could
/// hold a copy of the socket whose port is bound again here.
fn in_every_socket_mode(scenario: impl Future<Output = ()>) {
    const CHILD: &str = "WT_TEST_SOCKET_RELEASE_CHILD";
    if std::env::var_os(CHILD).is_some() {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .expect("runtime")
            .block_on(scenario);
        return;
    }
    let run = |test: &str, recv_runtime: &str, batch: &str| {
        let mut command = std::process::Command::new(std::env::current_exe().expect("test binary"));
        command
            .env(CHILD, "1")
            .env("WEBTRANSPORT_NATIVE_SERVER_RECV_RUNTIME", recv_runtime)
            .env("WEBTRANSPORT_NATIVE_UDP_SEND_BATCH", batch)
            .env("WEBTRANSPORT_NATIVE_UDP_SEND_EAGAIN_MODE", "wait");
        crate::test_support::run_exact_child(command, test, Duration::from_secs(60))
            .unwrap_or_else(|e| panic!("recv runtime {recv_runtime}, batch {batch}: {e}"));
    };
    let caller = std::thread::current();
    let test = caller.name().expect("test name");
    std::thread::scope(|modes| {
        for recv_runtime in ["shared", "dedicated"] {
            for batch in ["0", "16"] {
                modes.spawn(move || run(test, recv_runtime, batch));
            }
        }
    });
}

/// A 1.6 s round trip makes the closing period (three probe timeouts) last
/// about 8 to 10 s, far longer than the linger. At 600 ms it ends by itself
/// before the linger does, and no test here would need the cut. For the same
/// reason those tests lose the peer's answer to the close: a connection whose
/// peer confirmed it is dropped about 1 s later.
const SLOW_PATH: Duration = Duration::from_millis(800);

#[test]
fn a_slow_peer_neither_holds_the_socket_past_the_linger_nor_loses_its_close_code() {
    in_every_socket_mode(async {
        let mut server = Server::start(u64::MAX - 0x5201);
        let relay = Relay::start(server.port, SLOW_PATH).await;
        let peer = Peer::connect(relay.port).await;
        server.accepted().await;
        let addr = SocketAddr::from(([127, 0, 0, 1], server.port));

        relay.answers_lost.store(true, Ordering::SeqCst);
        server.begin_close();
        server.until_idle().await;
        let idle = Instant::now();
        let (took, notes) = server.drain(TIMING).await;

        assert!(
            took < TIMING.socket_release + TIMING.poll_interval * 3 + SLACK,
            "close() took {took:?}"
        );
        assert!(!server.released(), "the server still answers its slow peer");
        assert_eq!(notes, [SOCKET_HELD_LOG]);
        server.released_by_the_linger().await;
        let held = idle.elapsed();
        assert!(
            held >= ENDPOINT_LINGER,
            "the peer's closing period ended early ({held:?}), so this tested nothing"
        );
        // The last owner lets go an instant before its descriptor closes.
        until("the port is free after the linger", SLACK, || {
            std::net::UdpSocket::bind(addr).is_ok()
        })
        .await;
        assert_eq!(
            peer.close_code().await,
            Some(u64::from(SERVER_CLOSING_CLOSE_CODE))
        );
    });
}

/// Cutting the driver ends each connection a second time inside quinn, with
/// a transport error. Every session was accounted for before that.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_cut_adds_no_closed_event_and_changes_no_close_counter() {
    let mut server = Server::start(u64::MAX - 0x5202);
    let relay = Relay::start(server.port, SLOW_PATH).await;
    let _peer = Peer::connect(relay.port).await;
    let session = server.accepted().await;

    relay.answers_lost.store(true, Ordering::SeqCst);
    server.begin_close();
    server.until_idle().await;
    let counters = server.close_counters();
    assert_eq!(counters, [0, 1, 0], "one reaped session");
    assert!(!server.released(), "the cut is still to come");
    server.drain(TIMING).await;
    server.released_by_the_linger().await;
    tokio::time::sleep(Duration::from_millis(100)).await;

    assert_eq!(server.close_counters(), counters);
    match tokio::time::timeout(BOUND, server.events.recv()).await {
        Ok(Some(SessionEvent::Closed { id, .. })) => assert_eq!(id, session),
        other => panic!("expected the session's Closed event, got {other:?}"),
    }
    let end = tokio::time::timeout(BOUND, server.events.recv()).await;
    assert!(matches!(end, Ok(None)), "nothing after it: {end:?}");
}

/// Every peer loses the first closes and is told again only because the
/// server still answers what the peer sends, which takes a live driver.
async fn tell_again_after_a_lost_close(peers: &[Peer], relay: &Relay) {
    for _ in 0..12 {
        tokio::time::sleep(Duration::from_millis(20)).await;
        for peer in peers {
            let _ = peer.conn.send_datagram(b"still here");
        }
    }
    relay.muted.store(false, Ordering::SeqCst);
    for _ in 0..12 {
        for peer in peers {
            let _ = peer.conn.send_datagram(b"still here");
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

const LOSSY_PATH: Duration = Duration::from_millis(100);

/// The phase deadline caps only how long close() waits. A drain that goes
/// idle just before it still leaves the driver the full linger.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_drain_idle_just_before_the_grace_deadline_still_tells_every_peer() {
    let mut server = Server::start(u64::MAX - 0x5203);
    let relay = Relay::start(server.port, LOSSY_PATH).await;
    let peers = Peer::connect_many(relay.port, 16).await;
    for _ in &peers {
        server.accepted().await;
    }

    relay.muted.store(true, Ordering::SeqCst);
    server.begin_close();
    server.until_idle().await;
    let (took, _) = server
        .drain(CloseDrainTiming {
            grace_period: Duration::from_millis(10),
            ..TIMING
        })
        .await;
    assert!(took < SLACK, "the phase deadline caps the wait: {took:?}");
    tell_again_after_a_lost_close(&peers, &relay).await;

    assert_every_peer_sees_the_close(&peers).await;
    server.released_by_the_linger().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_aborting_close_does_not_wait_and_still_tells_every_peer() {
    let mut server = Server::start(u64::MAX - 0x5204);
    let relay = Relay::start(server.port, LOSSY_PATH).await;
    let direct = Peer::connect_many(server.port, 100).await;
    let lossy = Peer::connect_many(relay.port, 16).await;
    for _ in 0..direct.len() + lossy.len() {
        server.accepted().await;
    }

    relay.muted.store(true, Ordering::SeqCst);
    // No grace: the abort phase is what closes the sessions.
    let (took, notes) = server
        .drain(CloseDrainTiming {
            grace_period: Duration::ZERO,
            ..TIMING
        })
        .await;
    assert!(took < TIMING.socket_release, "no socket wait: {took:?}");
    assert_eq!(notes, Vec::<String>::new());
    tell_again_after_a_lost_close(&lossy, &relay).await;

    assert_every_peer_sees_the_close(&direct).await;
    assert_every_peer_sees_the_close(&lossy).await;
    server.released_by_the_linger().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_second_server_keeps_its_sessions_and_its_socket() {
    let mut closing = Server::start(u64::MAX - 0x5205);
    let mut other = Server::start(u64::MAX - 0x5206);
    let relay = Relay::start(closing.port, SLOW_PATH).await;
    let _slow = Peer::connect(relay.port).await;
    let peer = Peer::connect(other.port).await;
    closing.accepted().await;
    other.accepted().await;

    relay.answers_lost.store(true, Ordering::SeqCst);
    closing.begin_close();
    closing.drain(TIMING).await;
    closing.released_by_the_linger().await;

    assert!(!other.released());
    let before = other.metrics.datagrams_in.load(Ordering::SeqCst);
    peer.conn.send_datagram(b"ping").expect("a live session");
    until("the other server still receives", BOUND, || {
        other.metrics.datagrams_in.load(Ordering::SeqCst) > before
    })
    .await;
    Peer::connect(other.port).await;
    other.accepted().await;
    other.begin_close();
    other.drain(TIMING).await;
}

/// quinn keeps the socket in every connection, so a leaked clone outlives the
/// cut. The witness and the note must go on saying so.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_retained_connection_clone_is_still_reported_as_holding_the_socket() {
    let mut server = Server::start(u64::MAX - 0x5207);
    let _peer = Peer::connect(server.port).await;
    let session = server.accepted().await;
    let retained = crate::session_registry::for_tests()
        .get(&session)
        .expect("a live session")
        .conn;

    server.begin_close();
    let (took, notes) = server.drain(TIMING).await;

    assert_eq!(notes, [SOCKET_HELD_LOG]);
    assert!(!server.released());
    assert!(
        took < TIMING.socket_release + TIMING.poll_interval * 3 + SLACK,
        "close() took {took:?}"
    );
    drop(retained);
    until("the last clone frees the socket", BOUND, || {
        server.released()
    })
    .await;
}
