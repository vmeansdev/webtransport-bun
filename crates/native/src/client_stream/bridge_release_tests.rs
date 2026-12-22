//! Progressive release in the real write bridge over a real loopback stream:
//! send bytes come back as the transport accepts them, and every failure path
//! leaves the send counters at zero.

use super::client_stream_tests::{Loopback, loopback_pair_with};
use super::*;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

/// `maxQueuedBytesPerStream`: one write of this size fills the stream.
pub(super) const CAP: usize = 256 * 1024;
/// The peer's stream receive window: the transport accepts at most this much
/// beyond what the peer has read, so a cap-sized chunk cannot go in whole.
const WINDOW: usize = 32 * 1024;
const STEP: u64 = 16 * 1024;
const BOUND: Duration = Duration::from_secs(3);

pub(super) struct Rig {
    lb: Loopback,
    budget: StreamBudget,
    handle: Arc<ClientUniSendHandle>,
    pub(super) panic_owner: u64,
}

impl Rig {
    async fn new() -> Self {
        Self::on(BridgeRuntime::Server { owner: 0 }, None).await
    }

    pub(super) async fn on(runtime: BridgeRuntime, guard: Option<StreamGuard>) -> Self {
        let mut transport = wtransport::config::QuicTransportConfig::default();
        transport.stream_receive_window((WINDOW as u32).into());
        let lb = loopback_pair_with(Some(transport)).await;
        let budget = StreamBudget {
            server_metrics: Arc::new(crate::server_metrics::ServerMetrics::default()),
            session_metrics: Arc::new(crate::session_registry::SessionMetrics::default()),
            stream_queued: Arc::new(AtomicU64::new(0)),
            max_global: 1 << 30,
            max_session: 1 << 30,
            max_stream: CAP as u64,
            capacity_notify: StreamBudget::new_notify(),
            direction: BudgetDirection::Receive,
            backpressure_timeout_ms: 10_000,
            client_log: None,
        };
        let send = lb
            .client
            .open_uni()
            .await
            .expect("open")
            .await
            .expect("uni");
        let (tx, state) = spawn_uni_send_bridge_on(runtime, send, guard, Some(budget.clone()));
        let panic_owner = crate::panic_guard::panic_owner(&**state.as_ref().expect("write state"));
        let handle = Arc::new(ClientUniSendHandle::new_with_budget_and_slot(
            tx,
            Some(budget.clone()),
            state,
        ));
        Self {
            lb,
            budget,
            handle,
            panic_owner,
        }
    }

    /// Bytes the send half holds. The session has this one stream, so its
    /// send counter and the global counter agree after a release. The two
    /// atomic decrements in release_send are separately observable.
    fn queued(&self) -> (u64, u64) {
        let session = self
            .budget
            .session_metrics
            .queued_bytes_send
            .load(Ordering::SeqCst);
        let global = self
            .budget
            .server_metrics
            .queued_bytes_global_send
            .load(Ordering::SeqCst);
        (session, global)
    }

    pub(super) async fn wait_queued(&self, what: &str, check: impl Fn(u64) -> bool) -> u64 {
        let deadline = tokio::time::Instant::now() + BOUND;
        loop {
            let (queued, global) = self.queued();
            if queued == global && check(queued) {
                return queued;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "timed out: {what} (session {queued}, global {global})"
            );
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

    pub(super) fn write(
        &self,
        bytes: Vec<u8>,
    ) -> tokio::task::JoinHandle<std::result::Result<(), String>> {
        let handle = Arc::clone(&self.handle);
        tokio::spawn(async move { handle.write_bytes(bytes).await.map_err(|e| e.to_string()) })
    }

    pub(super) async fn wait_for_parked_write(&self) {
        tokio::time::timeout(BOUND, async {
            while self.budget.session_metrics.stream_send_line.len() != 1 {
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        })
        .await
        .expect("second write must be waiting before peer termination");
    }

    pub(super) async fn accept_peer(&self) -> wtransport::RecvStream {
        tokio::time::timeout(BOUND, self.lb.server.accept_uni())
            .await
            .expect("the peer sees the stream in time")
            .expect("accept uni")
    }
}

pub(super) fn payload(len: usize, seed: u8) -> Vec<u8> {
    (0..len)
        .map(|i| (i as u8).wrapping_mul(31) ^ seed)
        .collect()
}

async fn read_exactly(peer: &mut wtransport::RecvStream, len: usize) -> Vec<u8> {
    let mut got = vec![0u8; len];
    let mut filled = 0;
    tokio::time::timeout(BOUND, async {
        while filled < len {
            match peer.read(&mut got[filled..]).await.expect("peer read") {
                Some(n) => filled += n,
                None => panic!("EOF after {filled} of {len} bytes"),
            }
        }
    })
    .await
    .expect("the peer reads in time");
    got
}

pub(super) async fn settled(
    write: tokio::task::JoinHandle<std::result::Result<(), String>>,
) -> std::result::Result<(), String> {
    tokio::time::timeout(BOUND, write)
        .await
        .expect("the write settles in time")
        .expect("write task")
}

/// Zero now, and still zero a little later: a second release of the same
/// bytes would wrap the counters instead.
async fn assert_drained_once(rig: &Rig) {
    rig.wait_queued("every send byte is given back", |q| q == 0)
        .await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(rig.queued(), (0, 0), "no byte was released twice");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cap_sized_chunk_is_released_in_steps_as_the_peer_reads() {
    let rig = Rig::new().await;
    let data = payload(CAP, 1);
    settled(rig.write(data.clone())).await.expect("admitted");
    let mut peer = rig.accept_peer().await;

    let mut seen = vec![CAP as u64];
    let mut read = Vec::new();
    for _ in 0..3 {
        let last = *seen.last().unwrap();
        let now = rig
            .wait_queued("bytes the transport accepted are given back", |q| q < last)
            .await;
        assert!(now > 0, "released before the peer read the chunk");
        assert!(last - now >= STEP, "a step of {} bytes", last - now);
        seen.push(now);
        read.extend(read_exactly(&mut peer, WINDOW).await);
    }
    read.extend(read_exactly(&mut peer, CAP - read.len()).await);
    assert_eq!(read, data);
    assert_drained_once(&rig).await;
}

/// Before progressive release the first chunk held all of the stream's
/// bytes until the transport took its last byte, so a peer that reads
/// nothing kept the second write parked to its deadline.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_second_write_is_admitted_once_the_first_16_kib_is_accepted() {
    let rig = Rig::new().await;
    let first = payload(CAP, 2);
    let second = payload(STEP as usize, 3);
    settled(rig.write(first.clone())).await.expect("admitted");
    let parked = rig.write(second.clone());
    settled(parked)
        .await
        .expect("admitted while the peer has read nothing");
    let (session, global) = rig.queued();
    assert!(
        session > STEP && global > STEP,
        "both counters still include the unaccepted portion of the first chunk"
    );

    let mut peer = rig.accept_peer().await;
    let read = read_exactly(&mut peer, CAP + STEP as usize).await;
    assert_eq!(&read[..CAP], &first[..]);
    assert_eq!(&read[CAP..], &second[..]);
    assert_drained_once(&rig).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_reset_mid_chunk_gives_back_the_rest_once() {
    let rig = Rig::new().await;
    settled(rig.write(payload(CAP, 4))).await.expect("admitted");
    rig.wait_queued("part of the chunk was accepted", |q| {
        q > 0 && q < CAP as u64
    })
    .await;
    rig.handle.reset(7).expect("reset");
    assert_drained_once(&rig).await;
}

/// The bridge records the fault and closes the queue before the chunk's
/// bytes come back, so the write those bytes admit reports the fault
/// instead of resolving into a queue nobody drains.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_write_error_mid_chunk_records_the_fault_before_freeing_the_rest() {
    let rig = Rig::new().await;
    settled(rig.write(payload(CAP, 5))).await.expect("admitted");
    let mut peer = rig.accept_peer().await;
    rig.wait_queued("part of the chunk was accepted", |q| {
        q > 0 && q < CAP as u64
    })
    .await;
    let parked = rig.write(payload(CAP, 6));
    rig.wait_for_parked_write().await;
    peer.quic_stream_mut()
        .stop(
            wtransport::quinn::VarInt::from_u64(
                wtransport::proto::application_error::remap(9).into_inner(),
            )
            .unwrap(),
        )
        .expect("stop sending");
    let outcome = settled(parked).await;
    assert_eq!(
        outcome,
        Err("E_STOP_SENDING: stream stopped by peer (code 9)".to_string()),
        "parked write must preserve peer stop code"
    );
    assert_drained_once(&rig).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_sessions_end_mid_chunk_fails_the_parked_write_and_frees_every_byte() {
    let rig = Rig::new().await;
    settled(rig.write(payload(CAP, 7))).await.expect("admitted");
    rig.wait_queued("part of the chunk was accepted", |q| {
        q > 0 && q < CAP as u64
    })
    .await;
    let parked = rig.write(payload(CAP, 8));
    rig.wait_for_parked_write().await;
    rig.lb.server.close(0u32.into(), b"");
    assert_eq!(settled(parked).await, Err("E_SESSION_CLOSED".to_string()));
    assert!(rig.budget.session_metrics.lifecycle.is_closed());
    assert_drained_once(&rig).await;
}
