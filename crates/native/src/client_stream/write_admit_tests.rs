//! The write loop: piece sizes, the ask a waiting write makes, and its
//! per-piece deadline. A test stands in for the write bridge: chunks wait in
//! the command queue until the test drops them, which gives their bytes back.

use super::send_budget::SendChunk;
use super::write_admit::{WriteTarget, admit_write};
use super::*;
use crate::error::WtResult;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;

const KIB: u64 = 1024;
const STEP: u64 = 16 * KIB;
const BOUND: Duration = Duration::from_secs(3);
const LONG_MS: u64 = 10_000;

pub(super) struct Session {
    pub(super) server: Arc<crate::server_metrics::ServerMetrics>,
    pub(super) session: Arc<crate::session_registry::SessionMetrics>,
}

pub(super) struct Half {
    pub(super) handle: Arc<ClientUniSendHandle>,
    pub(super) rx: mpsc::Receiver<StreamCmd>,
}

pub(super) type Write = JoinHandle<std::result::Result<(), String>>;

impl Session {
    pub(super) fn new() -> Self {
        Self {
            server: Arc::default(),
            session: Arc::default(),
        }
    }

    /// A stream budget of this session: `session_half` is the session's
    /// send room.
    pub(super) fn budget(&self, session_half: u64, stream: u64, timeout_ms: u64) -> StreamBudget {
        StreamBudget {
            server_metrics: Arc::clone(&self.server),
            session_metrics: Arc::clone(&self.session),
            stream_queued: Arc::new(AtomicU64::new(0)),
            max_global: 1 << 40,
            max_session: 2 * session_half,
            max_stream: stream,
            capacity_notify: StreamBudget::new_notify(),
            direction: BudgetDirection::Receive,
            backpressure_timeout_ms: timeout_ms,
            client_log: None,
        }
    }

    pub(super) fn half(&self, budget: StreamBudget) -> Half {
        let (tx, rx) = mpsc::channel(STREAM_CHANNEL_CAPACITY);
        Half {
            handle: Arc::new(ClientUniSendHandle::new_with_budget(tx, Some(budget))),
            rx,
        }
    }

    pub(super) fn line_len(&self) -> usize {
        self.session.stream_send_line.len()
    }

    // Reserving and releasing update the two counters in separate steps.
    // Retry a transient mismatch while polling. Keep the strict comparison
    // below for settled operations, where any mismatch is a leak.
    fn matching_queued(&self) -> Option<u64> {
        let session = self.session.queued_bytes_send.load(Ordering::SeqCst);
        let global = self.server.queued_bytes_global_send.load(Ordering::SeqCst);
        (session == global).then_some(session)
    }

    pub(super) fn queued(&self) -> u64 {
        let session = self.session.queued_bytes_send.load(Ordering::SeqCst);
        let global = self.server.queued_bytes_global_send.load(Ordering::SeqCst);
        assert_eq!(session, global, "session and global send counters agree");
        session
    }

    pub(super) async fn wait_until(&self, what: &str, check: impl Fn(&Self) -> bool) {
        let deadline = tokio::time::Instant::now() + BOUND;
        while !check(self) {
            assert!(tokio::time::Instant::now() < deadline, "timed out: {what}");
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    }

    /// Start a write that cannot reserve at once and wait until it is in line.
    pub(super) async fn park(&self, half: &Half, len: u64) -> Write {
        let before = self.line_len();
        let write = half.write(len);
        self.wait_until("the write is in line", |s| s.line_len() == before + 1)
            .await;
        write
    }
}

impl Half {
    pub(super) fn write(&self, len: u64) -> Write {
        let handle = Arc::clone(&self.handle);
        tokio::spawn(async move {
            handle
                .write_bytes(vec![7; len as usize])
                .await
                .map_err(|e| e.to_string())
        })
    }

    pub(super) fn chunk(&mut self) -> SendChunk {
        match self.rx.try_recv() {
            Ok(StreamCmd::Data(chunk)) => chunk,
            Ok(_) => panic!("a control command where data was expected"),
            Err(e) => panic!("no chunk queued: {e:?}"),
        }
    }

    async fn next_chunk(&mut self) -> SendChunk {
        match tokio::time::timeout(BOUND, self.rx.recv())
            .await
            .expect("chunk enqueue deadline")
        {
            Some(StreamCmd::Data(chunk)) => chunk,
            Some(_) => panic!("a control command where data was expected"),
            None => panic!("writer closed before enqueue"),
        }
    }

    pub(super) fn chunk_sizes(&mut self) -> Vec<u64> {
        let mut sizes = Vec::new();
        while let Ok(cmd) = self.rx.try_recv() {
            if let StreamCmd::Data(chunk) = cmd {
                sizes.push(chunk.as_bytes().len() as u64);
            }
        }
        sizes
    }
}

pub(super) async fn settled(write: Write) -> std::result::Result<(), String> {
    tokio::time::timeout(BOUND, write)
        .await
        .expect("the write settles in time")
        .expect("write task")
}

pub(super) async fn pending(write: &Write) -> bool {
    tokio::time::sleep(Duration::from_millis(60)).await;
    !write.is_finished()
}

/// A bridge that takes each chunk and gives its bytes back after `hold`.
fn drain(mut rx: mpsc::Receiver<StreamCmd>, hold: Duration) -> JoinHandle<Vec<u64>> {
    tokio::spawn(async move {
        let mut sizes = Vec::new();
        while let Some(cmd) = rx.recv().await {
            if let StreamCmd::Data(chunk) = &cmd {
                sizes.push(chunk.as_bytes().len() as u64);
            }
            tokio::time::sleep(hold).await;
        }
        sizes
    })
}

/// Criterion 10: nobody waits, so the pieces are what they always were, and
/// a write that fits one piece goes to the bridge without a copy.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_unparked_lone_writer_gets_whole_pieces() {
    let s = Session::new();
    let budget = s.budget(1 << 20, 256 * KIB, LONG_MS).for_send();
    let (tx, mut rx) = mpsc::channel(STREAM_CHANNEL_CAPACITY);
    let finished = AtomicBool::new(false);
    let state = WriteState::new(BridgeRuntime::Server { owner: 0 });
    let target = || WriteTarget {
        tx: &tx,
        budget: Some(&budget),
        finished: &finished,
        state: &state,
    };
    let whole = vec![1u8; 100 * KIB as usize];
    let at = whole.as_ptr();
    admit_write(target(), whole).await.expect("admitted");
    match rx.try_recv() {
        Ok(StreamCmd::Data(chunk)) => assert_eq!(chunk.as_bytes().as_ptr(), at, "moved"),
        _ => panic!("one chunk"),
    }
    let sizes = drain(rx, Duration::ZERO);
    admit_write(target(), vec![2; 600 * KIB as usize])
        .await
        .expect("admitted");
    drop(tx);
    let sizes = tokio::time::timeout(BOUND, sizes)
        .await
        .expect("drained")
        .expect("drain");
    assert_eq!(sizes, vec![256 * KIB, 256 * KIB, 88 * KIB]);
    assert_eq!(s.queued(), 0);
}

/// G1 on a slow path: a lone write parked behind its own stream is admitted
/// as soon as one step of room appears, and then takes all the room there is.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_parked_lone_writers_piece_is_its_ask_one_step_then_the_room_there_is_r5() {
    let s = Session::new();
    let mut half = s.half(s.budget(1 << 20, 256 * KIB, LONG_MS));
    settled(half.write(256 * KIB))
        .await
        .expect("fills the stream");
    let mut held = half.chunk();
    let write = s.park(&half, 256 * KIB).await;
    held.release_part(STEP as usize);
    // Reservation updates the counters before enqueue. Wait for the data
    // itself and retain both chunks so neither grants unintended extra room.
    let first = half.next_chunk().await;
    assert_eq!(first.as_bytes().len() as u64, STEP);
    assert_eq!(s.queued(), 256 * KIB);
    s.wait_until("parked again", |s| s.line_len() == 1).await;
    held.release_part(40 * KIB as usize);
    let second = half.next_chunk().await;
    assert_eq!(second.as_bytes().len() as u64, 40 * KIB);
    assert_eq!(s.queued(), 256 * KIB);
    drop((first, second));
    drop(held);
    settled(write).await.expect("admitted in full");
    assert_eq!(
        half.chunk_sizes().iter().sum::<u64>(),
        256 * KIB - STEP - 40 * KIB
    );
}

/// With another ready place waiting, the first ready place takes one step
/// and goes to the back. (Once it is alone it takes the room there is, so
/// only the pieces granted while another place stood ready are pinned.)
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_contended_place_takes_one_step_and_rejoins_the_back_r4() {
    let s = Session::new();
    let budget = || s.budget(64 * KIB, 256 * KIB, LONG_MS);
    let mut holder = s.half(budget());
    settled(holder.write(64 * KIB))
        .await
        .expect("fills the session");
    let mut halves: Vec<Half> = (0..3).map(|_| s.half(budget())).collect();
    let mut writes = Vec::new();
    for half in &halves {
        writes.push(s.park(half, 128 * KIB).await);
    }
    drop(holder.chunk());
    s.wait_until("the freed room went in", |s| {
        s.matching_queued() == Some(64 * KIB)
            && !halves[0].rx.is_empty()
            && !halves[1].rx.is_empty()
    })
    .await;
    s.session.lifecycle.close();
    for write in writes {
        assert_eq!(settled(write).await.unwrap_err(), "E_SESSION_CLOSED");
    }
    assert_eq!(halves[0].chunk_sizes()[0], STEP, "b and c stood ready");
    assert_eq!(halves[1].chunk_sizes()[0], STEP, "c stood ready");
}

/// G1: the timeout bounds each piece, not the write. Each piece here waits
/// longer than half the timeout and the write takes longer than a timeout.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_deadline_restarts_with_every_piece() {
    let s = Session::new();
    let half = s.half(s.budget(STEP, 256 * KIB, 400));
    let Half { handle, rx } = half;
    let sizes = drain(rx, Duration::from_millis(250));
    let started = tokio::time::Instant::now();
    handle
        .write_bytes(vec![3; 3 * STEP as usize])
        .await
        .expect("each piece is admitted inside its own deadline");
    assert!(started.elapsed() > Duration::from_millis(400));
    drop(handle);
    let sizes = tokio::time::timeout(BOUND, sizes)
        .await
        .expect("drained")
        .expect("drain");
    assert_eq!(sizes, vec![STEP; 3]);
}

/// R6: room that frees with nobody announcing it is still found by the last
/// attempt at the deadline.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_last_attempt_at_the_deadline_takes_room_freed_unannounced_r6() {
    let s = Session::new();
    let half = s.half(s.budget(STEP, 256 * KIB, 300));
    s.session.queued_bytes_send.store(STEP, Ordering::SeqCst);
    s.server
        .queued_bytes_global_send
        .store(STEP, Ordering::SeqCst);
    let started = tokio::time::Instant::now();
    let write = s.park(&half, STEP).await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    s.session.queued_bytes_send.store(0, Ordering::SeqCst);
    s.server.queued_bytes_global_send.store(0, Ordering::SeqCst);
    assert!(pending(&write).await, "no wake came");
    settled(write).await.expect("the last attempt is admitted");
    assert!(started.elapsed() >= Duration::from_millis(290));
}

/// A stream cap above 256 commands of 16 KiB: the command queue fills before
/// the stream does, and the piece waiting for queue room still fails at its
/// deadline and gives its bytes back.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_full_command_queue_under_a_large_stream_cap_still_fails_at_the_deadline() {
    let s = Session::new();
    let half = s.half(s.budget(1 << 30, 8 << 20, 300));
    for _ in 0..STREAM_CHANNEL_CAPACITY {
        settled(half.write(STEP)).await.expect("queued");
    }
    let started = tokio::time::Instant::now();
    let outcome = settled(half.write(STEP)).await;
    assert_eq!(
        outcome,
        Err("E_BACKPRESSURE_TIMEOUT".to_string()),
        "expected exact write timeout"
    );
    assert!(started.elapsed() >= Duration::from_millis(290));
    assert_eq!(s.queued(), STREAM_CHANNEL_CAPACITY as u64 * STEP);
    drop(half);
    assert_eq!(s.queued(), 0);
}

/// h5: an accepted bidi stream's send budget is made on its first write and
/// shares its session's line, so that write waits behind the line.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_first_write_on_an_accepted_bidi_stream_joins_the_sessions_line() {
    let s = Session::new();
    let half_room = 32 * KIB;
    let mut holder = s.half(s.budget(half_room, 256 * KIB, LONG_MS));
    settled(holder.write(half_room))
        .await
        .expect("fills the session");
    let mut first = s.half(s.budget(half_room, 256 * KIB, LONG_MS));
    let first_write = s.park(&first, half_room).await;

    let (write_tx, mut write_rx) = mpsc::channel::<StreamCmd>(STREAM_CHANNEL_CAPACITY);
    let (_read_tx, read_rx) = mpsc::channel::<StreamChunk>(STREAM_CHANNEL_CAPACITY);
    let (stop_tx, _stop_rx) = oneshot::channel::<u32>();
    let bidi = Arc::new(ClientBidiStreamHandle::new(read_rx, write_tx, stop_tx));
    *bidi.budget.lock().unwrap() = BudgetSlot::Deferred(DeferredStreamBudgetConfig::new(
        Arc::clone(&s.server),
        Arc::clone(&s.session),
        1 << 40,
        2 * half_room,
        256 * KIB,
        LONG_MS,
    ));
    let writer = Arc::clone(&bidi);
    let bidi_write: Write = tokio::spawn(async move {
        writer
            .write_bytes(vec![9; 1024])
            .await
            .map_err(|e| e.to_string())
    });
    s.wait_until("the bidi write is in line", |s| s.line_len() == 2)
        .await;
    let mut held = holder.chunk();
    held.release_part(STEP as usize);
    let step = first.next_chunk().await;
    assert_eq!(s.queued(), half_room);
    assert_eq!(step.as_bytes().len() as u64, STEP);
    assert!(pending(&bidi_write).await, "behind the first place");
    drop((held, step));
    settled(bidi_write).await.expect("then the bidi write");
    settled(first_write)
        .await
        .expect("and the rest of the first write");
    assert!(matches!(write_rx.try_recv(), Ok(StreamCmd::Data(_))));
}

// ----- a waiting write settles when its half ends --------------------------

use super::client_stream_tests::loopback_pair_with;

#[derive(Clone, Copy, Debug)]
enum End {
    PeerStop,
    WriteError,
    ConnectionLost,
    Reset,
}

/// A real write bridge on a loopback stream whose next write waits behind
/// another place for session room that never frees. Ending the half is the
/// only thing that can settle it: no release reaches it.
async fn a_waiting_write_settles_when(end: End) -> std::result::Result<(), String> {
    const SESSION: u64 = 64 * KIB;
    let s = Session::new();
    let mut transport = wtransport::config::QuicTransportConfig::default();
    transport.stream_receive_window((32 * KIB as u32).into());
    let lb = loopback_pair_with(Some(transport)).await;
    let send = lb
        .client
        .open_uni()
        .await
        .expect("open")
        .await
        .expect("uni");
    let budget = s.budget(SESSION, 256 * KIB, LONG_MS);
    let (tx, state) = spawn_uni_send_bridge_on(
        BridgeRuntime::Server { owner: 0 },
        send,
        None,
        Some(budget.clone()),
    );
    let real = Half {
        handle: Arc::new(ClientUniSendHandle::new_with_budget_and_slot(
            tx,
            Some(budget),
            state,
        )),
        rx: mpsc::channel(1).1,
    };
    // In flight on the wire: all of it for an idle bridge, more than the
    // peer's window for one stuck mid-chunk.
    let first = if matches!(end, End::WriteError) {
        64 * KIB
    } else {
        KIB
    };
    settled(real.write(first)).await.expect("first write");
    let mut peer = tokio::time::timeout(BOUND, lb.server.accept_uni())
        .await
        .expect("the peer sees the stream")
        .expect("accept");
    if matches!(end, End::WriteError) {
        s.wait_until("the transport took part of the chunk", |s| {
            s.matching_queued()
                .is_some_and(|q| (1..64 * KIB).contains(&q))
        })
        .await;
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(s.queued() > 0, "the chunk is stuck mid-way");
    } else {
        let mut got = vec![0u8; KIB as usize];
        tokio::time::timeout(BOUND, peer.read_exact(&mut got))
            .await
            .expect("read in time")
            .expect("read");
        s.wait_until("the first write's bytes came back", |s| {
            s.matching_queued() == Some(0)
        })
        .await;
    }
    let mut holder = s.half(s.budget(SESSION, 256 * KIB, LONG_MS));
    settled(holder.write(SESSION - s.queued()))
        .await
        .expect("fills the session");
    let ahead = s.half(s.budget(SESSION, 256 * KIB, LONG_MS));
    let ahead_write = s.park(&ahead, 32 * KIB).await;
    let waiting = s.park(&real, 32 * KIB).await;
    assert!(pending(&waiting).await);

    let ended = tokio::time::Instant::now();
    match end {
        End::PeerStop | End::WriteError => peer
            .quic_stream_mut()
            .stop(
                wtransport::quinn::VarInt::from_u64(
                    wtransport::proto::application_error::remap(9).into_inner(),
                )
                .unwrap(),
            )
            .expect("stop sending"),
        End::ConnectionLost => lb.server.close(0u32.into(), b""),
        End::Reset => real.handle.reset(5).expect("reset"),
    }
    let outcome = settled(waiting).await;
    assert!(
        ended.elapsed() < Duration::from_secs(1),
        "{end:?}: settled at once, not at the deadline"
    );
    s.wait_until("its place is gone", |s| s.line_len() <= 1)
        .await;
    if matches!(end, End::WriteError) {
        // A stopped partial write returns at least the 32 KiB the sibling needs.
        settled(ahead_write).await.expect("unblocked sibling write");
        s.session.lifecycle.close();
    } else {
        s.session.lifecycle.close();
        assert_eq!(settled(ahead_write).await.unwrap_err(), "E_SESSION_CLOSED");
    }
    drop(holder.chunk());
    outcome
}

/// One test, run in turn: loopback pairs made side by side in parallel tests
/// can share a port on macOS, and the connection-loss case's close then
/// reaches another pair's handshake.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_waiting_write_settles_when_its_bridge_ends_or_it_is_reset() {
    let outcome = a_waiting_write_settles_when(End::PeerStop).await;
    assert_eq!(
        outcome,
        Err("E_STOP_SENDING: stream stopped by peer (code 9)".to_string()),
        "peer stop must preserve the application code"
    );
    let outcome = a_waiting_write_settles_when(End::WriteError).await;
    assert_eq!(
        outcome,
        Err("E_STOP_SENDING: stream stopped by peer (code 9)".to_string()),
        "write error must preserve the application code"
    );
    let outcome = a_waiting_write_settles_when(End::ConnectionLost).await;
    assert_eq!(
        outcome,
        Err("E_SESSION_CLOSED".to_string()),
        "connection lost"
    );
    let outcome = a_waiting_write_settles_when(End::Reset).await;
    assert_eq!(outcome, Err("E_STREAM_RESET".to_string()), "reset");
}

#[derive(Clone, Copy, Debug)]
enum LocalEnd {
    Finish,
    FinishWait,
    Dispose,
}

/// A write waiting behind another place for session room that never frees,
/// on a uni or a bidi handle whose bridge is the test; `end` runs on the
/// handle and must settle the write at once.
async fn a_waiting_write_settles_on_local(end: LocalEnd, bidi: bool) {
    const SESSION: u64 = 32 * KIB;
    let s = Session::new();
    let mut holder = s.half(s.budget(SESSION, 256 * KIB, LONG_MS));
    settled(holder.write(SESSION))
        .await
        .expect("fills the session");
    let ahead = s.half(s.budget(SESSION, 256 * KIB, LONG_MS));
    let ahead_write = s.park(&ahead, STEP).await;

    let (tx, mut rx) = mpsc::channel::<StreamCmd>(STREAM_CHANNEL_CAPACITY);
    let ended: Box<dyn Fn() -> Write + Send>;
    let waiting = if bidi {
        let (_read_tx, read_rx) = mpsc::channel::<StreamChunk>(STREAM_CHANNEL_CAPACITY);
        let (stop_tx, _stop_rx) = oneshot::channel::<u32>();
        let handle = Arc::new(ClientBidiStreamHandle::new(read_rx, tx, stop_tx));
        *handle.budget.lock().unwrap() = BudgetSlot::Deferred(DeferredStreamBudgetConfig::new(
            Arc::clone(&s.server),
            Arc::clone(&s.session),
            1 << 40,
            2 * SESSION,
            256 * KIB,
            LONG_MS,
        ));
        let writer = Arc::clone(&handle);
        let write: Write = tokio::spawn(async move {
            writer
                .write_bytes(vec![1; 1024])
                .await
                .map_err(|e| e.to_string())
        });
        ended = Box::new(move || {
            let handle = Arc::clone(&handle);
            tokio::spawn(async move {
                match end {
                    LocalEnd::Finish => handle.finish_inner().map_err(|e| e.to_string()),
                    LocalEnd::FinishWait => {
                        handle.finish_wait_inner().await.map_err(|e| e.to_string())
                    }
                    LocalEnd::Dispose => handle.dispose().map_err(|e| e.to_string()),
                }
            })
        });
        write
    } else {
        let handle = Arc::new(ClientUniSendHandle::new_with_budget(
            tx,
            Some(s.budget(SESSION, 256 * KIB, LONG_MS)),
        ));
        let writer = Arc::clone(&handle);
        let write: Write = tokio::spawn(async move {
            writer
                .write_bytes(vec![1; 1024])
                .await
                .map_err(|e| e.to_string())
        });
        ended = Box::new(move || {
            let handle = Arc::clone(&handle);
            tokio::spawn(async move {
                match end {
                    LocalEnd::Finish => handle.finish().map_err(|e| e.to_string()),
                    LocalEnd::FinishWait => {
                        handle.finish_wait_inner().await.map_err(|e| e.to_string())
                    }
                    LocalEnd::Dispose => handle.dispose().map_err(|e| e.to_string()),
                }
            })
        });
        write
    };
    s.wait_until("the write waits", |s| s.line_len() == 2).await;
    assert!(pending(&waiting).await);
    let at = tokio::time::Instant::now();
    let ending = ended();
    assert_eq!(
        settled(waiting).await,
        Err("E_STREAM_RESET".to_string()),
        "{end:?} bidi={bidi}"
    );
    assert!(at.elapsed() < Duration::from_secs(1), "{end:?} bidi={bidi}");
    assert_eq!(s.line_len(), 1, "its place is gone");
    if matches!(end, LocalEnd::FinishWait) {
        match tokio::time::timeout(BOUND, rx.recv())
            .await
            .expect("FIN reply requested")
        {
            Some(StreamCmd::FinishWithAck(done)) => {
                done.send(Ok(())).expect("finish receiver alive")
            }
            _ => panic!("finishWait must request acknowledgement"),
        }
    }
    settled(ending)
        .await
        .expect("local stream termination must succeed");
    if matches!(end, LocalEnd::Finish) {
        assert!(matches!(
            tokio::time::timeout(BOUND, rx.recv()).await,
            Ok(Some(StreamCmd::Finish))
        ));
    }
    s.session.lifecycle.close();
    assert_eq!(settled(ahead_write).await.unwrap_err(), "E_SESSION_CLOSED");
    drop(holder.chunk());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_waiting_write_settles_on_finish() {
    a_waiting_write_settles_on_local(LocalEnd::Finish, false).await;
    a_waiting_write_settles_on_local(LocalEnd::Finish, true).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_waiting_write_settles_on_finish_wait() {
    a_waiting_write_settles_on_local(LocalEnd::FinishWait, false).await;
    a_waiting_write_settles_on_local(LocalEnd::FinishWait, true).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_waiting_write_settles_on_dispose() {
    a_waiting_write_settles_on_local(LocalEnd::Dispose, false).await;
    a_waiting_write_settles_on_local(LocalEnd::Dispose, true).await;
}

// ----- the write gate -------------------------------------------------------

/// One uni handle whose bridge is the test, with its write state in hand.
struct Gated {
    handle: Arc<ClientUniSendHandle>,
    rx: mpsc::Receiver<StreamCmd>,
    state: Arc<WriteState>,
}

impl Gated {
    fn new(s: &Session, budget: StreamBudget) -> Self {
        Self::with_state(
            s,
            budget,
            WriteState::new(BridgeRuntime::Server { owner: 0 }),
        )
    }

    fn with_state(s: &Session, budget: StreamBudget, state: Arc<WriteState>) -> Self {
        let (tx, rx) = mpsc::channel(STREAM_CHANNEL_CAPACITY);
        let handle = Arc::new(ClientUniSendHandle::new_with_budget_and_slot(
            tx,
            Some(budget),
            Some(Arc::clone(&state)),
        ));
        let _ = s;
        Self { handle, rx, state }
    }

    fn write(&self, len: u64, fill: u8) -> Write {
        let handle = Arc::clone(&self.handle);
        tokio::spawn(async move {
            handle
                .write_bytes(vec![fill; len as usize])
                .await
                .map_err(|e| e.to_string())
        })
    }

    /// Bytes queued so far, in queue order; dropping them frees their room.
    fn take_bytes(&mut self) -> Vec<u8> {
        let mut out = Vec::new();
        while let Ok(cmd) = self.rx.try_recv() {
            if let StreamCmd::Data(chunk) = cmd {
                out.extend_from_slice(chunk.as_bytes());
            }
        }
        out
    }
}

/// Wait for both counters to observe the writer actually blocking.
async fn waiting_write(s: &Session, write: &Write, waits: u64) {
    s.wait_until("write must register its wait", |s| {
        s.session.stream_write_wait_count.load(Ordering::SeqCst) == waits
            && s.server.stream_write_wait_count.load(Ordering::SeqCst) == waits
    })
    .await;
    assert!(
        !write.is_finished(),
        "the observed write must remain pending"
    );
}

/// G3: two writes on one stream, each larger than the session's room, go in
/// whole and in the order they started.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn two_concurrent_writes_on_one_stream_are_admitted_whole_in_order_g3() {
    let s = Session::new();
    let mut g = Gated::new(&s, s.budget(STEP, 256 * KIB, LONG_MS));
    let first = g.write(4 * STEP, 1);
    s.wait_until("the first writer holds the gate", |s| s.line_len() == 1)
        .await;
    let second = g.write(4 * STEP, 2);
    let mut got = Vec::new();
    let deadline = tokio::time::Instant::now() + BOUND;
    while got.len() < 8 * STEP as usize {
        assert!(tokio::time::Instant::now() < deadline, "drained in time");
        got.extend(g.take_bytes());
        tokio::time::sleep(Duration::from_millis(2)).await;
    }
    settled(first).await.expect("first");
    settled(second).await.expect("second");
    assert_eq!(got.len(), 8 * STEP as usize);
    let switch = got.iter().position(|&b| b == 2).expect("second bytes");
    assert_eq!(
        switch,
        4 * STEP as usize,
        "the first write went in whole first"
    );
    assert!(got[..switch].iter().all(|&b| b == 1));
    assert!(got[switch..].iter().all(|&b| b == 2), "no interleaving");
}

/// A write waiting behind a long write that keeps progressing fails at its
/// own deadline; the long write is not affected.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_gate_waiter_fails_at_its_own_deadline() {
    let s = Session::new();
    let g = Gated::new(&s, s.budget(STEP, 256 * KIB, 300));
    let Gated { handle, rx, state } = g;
    let long = {
        let handle = Arc::clone(&handle);
        tokio::spawn(async move {
            handle
                .write_bytes(vec![1; 8 * STEP as usize])
                .await
                .map_err(|e| e.to_string())
        })
    };
    s.wait_until("the first writer holds the gate", |s| s.line_len() == 1)
        .await;
    let started = tokio::time::Instant::now();
    let waiter = {
        let handle = Arc::clone(&handle);
        tokio::spawn(async move {
            handle
                .write_bytes(vec![2; 10])
                .await
                .map_err(|e| e.to_string())
        })
    };
    let drained = drain(rx, Duration::from_millis(100));
    let outcome = settled(waiter).await;
    assert_eq!(
        outcome,
        Err("E_BACKPRESSURE_TIMEOUT".to_string()),
        "expected exact write timeout"
    );
    let waited = started.elapsed();
    assert!(
        waited >= Duration::from_millis(290) && waited < Duration::from_millis(1000),
        "{waited:?}"
    );
    tokio::time::timeout(Duration::from_secs(5), long)
        .await
        .expect("long write settles")
        .expect("task")
        .expect("the long write keeps progressing and completes");
    assert_eq!(state.abort.code(), None);
    drop(handle);
    let sizes = tokio::time::timeout(BOUND, drained)
        .await
        .expect("drained")
        .expect("drain");
    assert_eq!(sizes.iter().sum::<u64>(), 8 * STEP);
}

/// Poll the gate waiter before allowing the holder to observe the reset, so
/// its failure cannot depend on the holder releasing the gate.
#[tokio::test]
async fn a_gate_waiter_settles_at_once_on_reset() {
    let s = Session::new();
    let g = Gated::new(&s, s.budget(1 << 30, 1 << 30, LONG_MS));
    g.fill_queue().await;
    let mut holder = Box::pin(g.handle.write_bytes(vec![1; 10]));
    assert!(poll_once(holder.as_mut()).is_none());
    let mut waiter = Box::pin(g.handle.write_bytes(vec![2; 10]));
    assert!(poll_once(waiter.as_mut()).is_none());

    g.handle.reset(3).expect("reset");
    let result =
        poll_once(waiter.as_mut()).expect("waiter observes reset with the gate still held");
    assert_eq!(result.unwrap_err().to_string(), "E_STREAM_RESET");
    assert!(!g.state.gate.is_free());
    let result =
        poll_once(holder.as_mut()).expect("holder observes reset with the channel still full");
    assert_eq!(result.unwrap_err().to_string(), "E_STREAM_RESET");
    assert!(g.state.gate.is_free());
}

/// Nothing admitted: the gate is free again and the half is untouched.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_failed_timed_out_or_dropped_write_leaves_the_gate_free() {
    for dropped in [false, true] {
        let s = Session::new();
        let mut holder = s.half(s.budget(STEP, 256 * KIB, LONG_MS));
        settled(holder.write(STEP))
            .await
            .expect("fills the session");
        let mut g = Gated::new(&s, s.budget(STEP, 256 * KIB, 300));
        let first = g.write(STEP, 1);
        s.wait_until("the write waits for room", |s| s.line_len() == 1)
            .await;
        if dropped {
            first.abort();
            let cancelled = tokio::time::timeout(BOUND, first)
                .await
                .expect("aborted write must join")
                .expect_err("write must be cancelled");
            assert!(cancelled.is_cancelled(), "aborted writer panicked");
        } else {
            let outcome = settled(first).await;
            assert!(outcome.is_err_and(|e| e == "E_BACKPRESSURE_TIMEOUT"));
        }
        assert_eq!(s.line_len(), 0);
        drop(holder.chunk());
        settled(g.write(STEP, 2))
            .await
            .expect("the next write takes the gate");
        assert_eq!(g.take_bytes(), vec![2; STEP as usize]);
        assert_eq!(g.state.abort.code(), None, "dropped={dropped}");
    }
}

/// A write that leaves a prefix queued and fails, or is dropped, ends the
/// half with a reset before the next write gets the gate, and that write
/// fails: nothing may follow truncated data.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_write_that_leaves_a_prefix_resets_the_half_before_the_next_waiter() {
    for dropped in [false, true] {
        let s = Session::new();
        let mut g = Gated::new(&s, s.budget(STEP, 256 * KIB, 300));
        let first = g.write(3 * STEP, 1);
        s.wait_until("one step went in and the rest waits", |s| {
            s.matching_queued() == Some(STEP) && s.line_len() == 1
        })
        .await;
        let waiter = g.write(10, 2);
        waiting_write(&s, &waiter, 2).await;
        let expected = if dropped {
            first.abort();
            let cancelled = tokio::time::timeout(BOUND, first)
                .await
                .expect("aborted write must join")
                .expect_err("write must be cancelled");
            assert!(cancelled.is_cancelled(), "aborted writer panicked");
            "E_STREAM_RESET"
        } else {
            let outcome = settled(first).await;
            assert!(outcome.is_err_and(|e| e == "E_BACKPRESSURE_TIMEOUT"));
            "E_BACKPRESSURE_TIMEOUT"
        };
        let outcome = settled(waiter).await;
        assert!(
            outcome.as_ref().is_err_and(|e| e == expected),
            "dropped={dropped}: {outcome:?}"
        );
        assert_eq!(g.state.abort.code(), Some(0), "reset with the local code");
        assert_eq!(g.take_bytes(), vec![1; STEP as usize], "only the prefix");
        assert_eq!(s.line_len(), 0);
    }
}

/// Many writes contend for one stream's gate while a bridge on another thread
/// drains: each write's bytes go in whole and every write completes.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn writes_racing_for_one_gate_never_interleave_or_stall() {
    const WRITERS: u8 = 4;
    const ROUNDS: u32 = 2000;
    let s = Session::new();
    let g = Gated::new(&s, s.budget(STEP, 256 * KIB, 2000));
    let Gated { handle, mut rx, .. } = g;
    let (seen_tx, mut seen_rx) = mpsc::unbounded_channel::<Vec<u8>>();
    let bridge = tokio::spawn(async move {
        while let Some(cmd) = rx.recv().await {
            if let StreamCmd::Data(chunk) = &cmd {
                let _ = seen_tx.send(chunk.as_bytes().to_vec());
            }
        }
    });
    let started = tokio::time::Instant::now();
    for round in 0..ROUNDS {
        let writes: Vec<_> = (1..=WRITERS)
            .map(|fill| {
                let handle = Arc::clone(&handle);
                tokio::spawn(async move {
                    handle
                        .write_bytes(vec![fill; (STEP + 100) as usize])
                        .await
                        .map_err(|e| e.to_string())
                })
            })
            .collect();
        for write in writes {
            assert!(settled(write).await.is_ok(), "round {round}");
        }
        let mut bytes = Vec::new();
        while bytes.len() < WRITERS as usize * (STEP + 100) as usize {
            let chunk = tokio::time::timeout(BOUND, seen_rx.recv())
                .await
                .expect("chunk in time")
                .expect("bridge");
            bytes.extend(chunk);
        }
        let size = (STEP + 100) as usize;
        assert_eq!(bytes.len(), WRITERS as usize * size);
        let mut ids = Vec::new();
        for chunk in bytes.chunks_exact(size) {
            assert!(
                chunk.iter().all(|&byte| byte == chunk[0]),
                "round {round}: writes interleaved"
            );
            ids.push(chunk[0]);
        }
        ids.sort_unstable();
        assert_eq!(ids, (1..=WRITERS).collect::<Vec<_>>(), "round {round}");
        assert!(started.elapsed() < Duration::from_secs(120), "time limit");
    }
    drop(handle);
    tokio::time::timeout(BOUND, bridge)
        .await
        .expect("bridge ends")
        .expect("bridge");
    assert_eq!(s.queued(), 0);
    assert_eq!(s.line_len(), 0);
}

/// Session close with writes waiting in the line and for gates: every write
/// settles with E_SESSION_CLOSED, the line empties, every gate is free and
/// the send counters reach zero once the queued chunks are gone.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn session_close_settles_every_waiting_write_and_frees_everything() {
    let s = Session::new();
    let mut streams: Vec<Gated> = (0..4)
        .map(|_| Gated::new(&s, s.budget(STEP, 256 * KIB, LONG_MS)))
        .collect();
    let mut writes = Vec::new();
    for (index, g) in streams.iter().enumerate() {
        let first = g.write(2 * STEP, 1);
        waiting_write(&s, &first, 2 * index as u64 + 1).await;
        let second = g.write(10, 2);
        waiting_write(&s, &second, 2 * index as u64 + 2).await;
        writes.extend([first, second]);
    }
    s.wait_until("the first holder admitted, the rest wait", |s| {
        s.matching_queued() == Some(STEP) && s.line_len() == 4
    })
    .await;
    s.session.lifecycle.close();
    let mut closed = 0;
    for write in writes {
        match settled(write).await {
            Err(e) if e == "E_SESSION_CLOSED" => closed += 1,
            other => assert!(other.is_err(), "{other:?}"),
        }
    }
    assert_eq!(closed, 8, "every write reports the session's end");
    assert_eq!(s.line_len(), 0);
    for g in &mut streams {
        g.take_bytes();
        assert!(g.state.gate.is_free(), "gate free");
    }
    assert_eq!(s.queued(), 0);
}

// A peer may stop a sibling before its session close reaches this writer.
// Hold the sibling's reservation instead of relying on packet timing.
#[tokio::test]
async fn sibling_release_can_finish_admission_only_while_the_session_is_live() {
    for close_first in [false, true] {
        let s = Session::new();
        let mut sibling = s.half(s.budget(2 * STEP, 2 * STEP, LONG_MS));
        let mut writer = s.half(s.budget(2 * STEP, 2 * STEP, LONG_MS));
        settled(sibling.write(STEP)).await.unwrap();
        let held = sibling.chunk();
        let write = s.park(&writer, 2 * STEP).await;
        assert_eq!(s.queued(), 2 * STEP);
        if close_first {
            s.session.lifecycle.close();
            drop(held);
            assert_eq!(settled(write).await.unwrap_err(), "E_SESSION_CLOSED");
            assert_eq!(s.queued(), STEP);
            assert_eq!(writer.chunk_sizes(), [STEP]);
        } else {
            drop(held);
            settled(write).await.unwrap();
            s.session.lifecycle.close();
            assert_eq!(s.queued(), 2 * STEP);
            assert_eq!(writer.chunk_sizes(), [STEP, STEP]);
        }
        assert_eq!(s.line_len(), 0);
        assert_eq!(s.queued(), 0);
    }
}

// ----- the FIN only while no write is active (Amendment A1) -----------------

/// What reached the half's command queue, in order.
#[derive(Debug, PartialEq)]
enum Seen {
    /// A data chunk: its fill byte and length.
    Data(u8, usize),
    Finish,
    FinishWithAck,
}

impl Gated {
    /// Every command queued so far; a FinishWithAck is answered Ok. Fillers
    /// (fill byte 0) are left out.
    fn seen(&mut self) -> Vec<Seen> {
        let mut out = Vec::new();
        while let Ok(cmd) = self.rx.try_recv() {
            match cmd {
                StreamCmd::Data(chunk) if chunk.as_bytes().first() == Some(&0) => {}
                StreamCmd::Data(chunk) => {
                    out.push(Seen::Data(chunk.as_bytes()[0], chunk.as_bytes().len()))
                }
                StreamCmd::Finish => out.push(Seen::Finish),
                StreamCmd::FinishWithAck(done) => {
                    let _ = done.send(Ok(()));
                    out.push(Seen::FinishWithAck);
                }
            }
        }
        out
    }

    /// Fill the command queue with one-byte chunks (fill byte 0) nobody
    /// drains, so the next write holds the gate while it waits to enqueue.
    async fn fill_queue(&self) {
        for _ in 0..STREAM_CHANNEL_CAPACITY {
            settled(self.write(1, 0)).await.expect("filler");
        }
    }

    /// Drop `n` queued fillers, making room for `n` commands.
    fn drop_fillers(&mut self, n: usize) {
        for _ in 0..n {
            match self.rx.try_recv() {
                Ok(StreamCmd::Data(chunk)) => assert_eq!(chunk.as_bytes(), [0]),
                _ => panic!("a filler"),
            }
        }
    }
}

type Pinned<'a> = std::pin::Pin<Box<dyn std::future::Future<Output = WtResult<()>> + Send + 'a>>;

/// Poll `fut` by hand every millisecond until it is ready or `until` holds.
async fn drive(fut: &mut Pinned<'_>, until: impl Fn() -> bool) -> Option<WtResult<()>> {
    let deadline = tokio::time::Instant::now() + BOUND;
    loop {
        if let Some(done) = poll_once(fut.as_mut()) {
            return Some(done);
        }
        if until() {
            return None;
        }
        assert!(tokio::time::Instant::now() < deadline, "drive timed out");
        tokio::time::sleep(Duration::from_millis(1)).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn finish_with_no_write_in_flight_queues_one_fin() {
    let s = Session::new();
    let mut g = Gated::new(&s, s.budget(STEP, 256 * KIB, LONG_MS));
    settled(g.write(10, 1)).await.expect("write");
    g.handle.finish().expect("finish");
    g.handle.finish().expect("again");
    assert_eq!(g.seen(), vec![Seen::Data(1, 10), Seen::Finish]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn finish_during_a_write_that_admitted_nothing_rejects_it_and_fins_cleanly() {
    let s = Session::new();
    let mut holder = s.half(s.budget(STEP, 256 * KIB, LONG_MS));
    settled(holder.write(STEP))
        .await
        .expect("fills the session");
    let mut g = Gated::new(&s, s.budget(STEP, 256 * KIB, LONG_MS));
    let write = s
        .park(
            &Half {
                handle: Arc::clone(&g.handle),
                rx: mpsc::channel(1).1,
            },
            STEP,
        )
        .await;
    g.handle.finish().expect("finish");
    assert_eq!(settled(write).await, Err("E_STREAM_RESET".to_string()));
    assert_eq!(g.seen(), vec![Seen::Finish]);
    assert_eq!(g.state.abort.code(), None);
    drop(holder.chunk());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn finish_during_a_write_with_a_prefix_resets_and_never_fins() {
    let s = Session::new();
    let mut g = Gated::new(&s, s.budget(STEP, 256 * KIB, LONG_MS));
    let write = g.write(3 * STEP, 1);
    s.wait_until("a step went in and the rest waits", |s| {
        g.rx.len() == 1 && s.line_len() == 1
    })
    .await;
    g.handle.finish().expect("finish");
    assert_eq!(settled(write).await.unwrap_err(), "E_STREAM_RESET");
    assert_eq!(
        g.seen(),
        vec![Seen::Data(1, STEP as usize)],
        "no FIN after the prefix"
    );
    assert_eq!(g.state.abort.code(), Some(0));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn finish_cannot_queue_a_fin_after_the_writer_it_woke_has_reset() {
    let s = Session::new();
    let (tx, mut rx) = mpsc::channel(STREAM_CHANNEL_CAPACITY);
    let (_read_tx, read_rx) = mpsc::channel(1);
    let (stop_tx, _stop_rx) = oneshot::channel();
    let handle = Arc::new(ClientBidiStreamHandle::new(read_rx, tx, stop_tx));
    *handle.budget.lock().unwrap() = BudgetSlot::Installed(s.budget(STEP, 256 * KIB, LONG_MS));
    let writer = Arc::clone(&handle);
    let (done, outcome) = std::sync::mpsc::channel();
    tokio::spawn(async move {
        let result = writer.write_bytes(vec![1; 3 * STEP as usize]).await;
        done.send(result.map_err(|e| e.to_string())).unwrap();
    });
    let prefix = tokio::time::timeout(BOUND, rx.recv())
        .await
        .expect("prefix queued in time")
        .expect("writer sent a command");
    assert!(matches!(&prefix, StreamCmd::Data(chunk) if chunk.as_bytes().len() == STEP as usize));

    // finish() wakes the writer before it looks up the sender to claim the
    // FIN. Hold that lookup until the writer has reset the half and exited.
    std::thread::scope(|scope| {
        let _sender = handle.write_tx.lock().unwrap();
        scope.spawn(|| handle.finish().expect("finish"));
        let result = outcome.recv_timeout(BOUND).expect("woken writer exits");
        assert_eq!(result, Err("E_STREAM_RESET".to_string()));
        assert_eq!(handle.write_state().unwrap().abort.code(), Some(0));
    });
    assert!(rx.is_empty(), "no FIN after the prefix");
    drop(prefix);
    assert_eq!(s.queued(), 0);
}

/// The write's last piece is past its finish check, waiting to enqueue, when
/// finish() lands: the write completes, then exactly one FIN follows.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn finish_racing_a_writes_last_piece_gives_the_whole_write_then_one_fin() {
    let s = Session::new();
    let mut g = Gated::new(&s, s.budget(1 << 30, 1 << 30, LONG_MS));
    g.fill_queue().await;
    let write = g.write(10, 1);
    waiting_write(&s, &write, 1).await;
    g.handle.finish().expect("finish");
    g.drop_fillers(STREAM_CHANNEL_CAPACITY);
    settled(write).await.expect("the write completes");
    s.wait_until("the FIN is queued", |_| !g.rx.is_empty())
        .await;
    tokio::time::sleep(Duration::from_millis(20)).await;
    assert_eq!(g.seen(), vec![Seen::Data(1, 10), Seen::Finish]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn finish_wait_waits_for_the_write_in_flight() {
    let s = Session::new();
    let mut g = Gated::new(&s, s.budget(1 << 30, 1 << 30, LONG_MS));
    g.fill_queue().await;
    let write = g.write(10, 1);
    waiting_write(&s, &write, 1).await;
    let handle = Arc::clone(&g.handle);
    let mut finishing = Box::pin(async move { handle.finish_wait_inner().await });
    assert!(
        poll_once(finishing.as_mut()).is_none(),
        "finish must wait for the in-flight write"
    );
    let finishing = tokio::spawn(async move { finishing.await.map_err(|e| e.to_string()) });
    g.drop_fillers(STREAM_CHANNEL_CAPACITY);
    settled(write).await.expect("the write completes");
    s.wait_until("the FIN is queued", |_| g.rx.len() >= 2).await;
    assert_eq!(g.seen(), vec![Seen::Data(1, 10), Seen::FinishWithAck]);
    settled(finishing)
        .await
        .expect("finishWait reports the FIN");
}

/// finishWait behind a write that leaves a prefix: the half is reset, no FIN
/// is queued, and finishWait reports the write's error.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn finish_wait_behind_a_truncated_write_reports_the_reset() {
    let s = Session::new();
    let mut g = Gated::new(&s, s.budget(STEP, 256 * KIB, 300));
    let write = g.write(3 * STEP, 1);
    s.wait_until("a step went in and the rest waits", |s| {
        s.matching_queued() == Some(STEP) && s.line_len() == 1
    })
    .await;
    let handle = Arc::clone(&g.handle);
    let finishing =
        tokio::spawn(async move { handle.finish_wait_inner().await.map_err(|e| e.to_string()) });
    assert_eq!(settled(write).await.unwrap_err(), "E_STREAM_RESET");
    let outcome = settled(finishing).await;
    assert_eq!(outcome.unwrap_err(), "E_STREAM_RESET");
    assert_eq!(
        g.seen(),
        vec![Seen::Data(1, STEP as usize)],
        "no FIN after the prefix"
    );
    assert_eq!(g.state.abort.code(), Some(0));
}

#[derive(Clone, Copy, Debug)]
enum WaiterLeaves {
    Ended,
    Deadline,
    Dropped,
}

/// A1 tests 1-3: the holder exits and hands the gate to a waiter that has not
/// run since; finish() lands in between; the waiter then leaves without ever
/// writing. Exactly one FIN, after the holder's data.
async fn finish_between_a_holders_exit_and_the_next_waiters_poll(leaves: WaiterLeaves) {
    let s = Session::new();
    let timeout = if matches!(leaves, WaiterLeaves::Deadline) {
        50
    } else {
        LONG_MS
    };
    // A full channel defers FIN. Give the fixture's Tokio runtime ownership
    // of that task so its workers are joined when this test ends. The addon
    // normally uses a process-lifetime runtime, which survives libtest exit.
    let mut state = WriteState::new(BridgeRuntime::Server { owner: 0 });
    Arc::get_mut(&mut state)
        .expect("unique before construction")
        .fixture_runtime = Some(tokio::runtime::Handle::current());
    let mut g = Gated::with_state(&s, s.budget(1 << 30, 1 << 30, timeout), state);
    g.fill_queue().await;
    let holder = g.write(10, 1);
    waiting_write(&s, &holder, 1).await;
    let handle = Arc::clone(&g.handle);
    let mut waiter: Pinned<'_> = Box::pin(async move { handle.write_bytes(vec![2; 10]).await });
    assert!(poll_once(waiter.as_mut()).is_none(), "queued on the gate");
    g.drop_fillers(1);
    settled(holder).await.expect("the holder exits");
    if matches!(leaves, WaiterLeaves::Deadline) {
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    g.handle.finish().expect("finish");
    match leaves {
        WaiterLeaves::Dropped => drop(waiter),
        _ => {
            let outcome = drive(&mut waiter, || false).await.expect("settles");
            assert!(outcome.is_err(), "{leaves:?}: the waiter never writes");
        }
    }
    g.drop_fillers(STREAM_CHANNEL_CAPACITY - 1);
    s.wait_until("the FIN is queued", |_| g.rx.len() >= 2).await;
    tokio::time::sleep(Duration::from_millis(20)).await;
    assert_eq!(
        g.seen(),
        vec![Seen::Data(1, 10), Seen::Finish],
        "{leaves:?}"
    );
    assert_eq!(g.state.abort.code(), None);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a1_finish_between_holder_and_waiter_the_waiter_leaving_by_ended() {
    finish_between_a_holders_exit_and_the_next_waiters_poll(WaiterLeaves::Ended).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a1_finish_between_holder_and_waiter_the_waiter_past_its_deadline() {
    finish_between_a_holders_exit_and_the_next_waiters_poll(WaiterLeaves::Deadline).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a1_finish_between_holder_and_waiter_the_waiter_dropped() {
    finish_between_a_holders_exit_and_the_next_waiters_poll(WaiterLeaves::Dropped).await;
}

/// A1 test 4: the holder exits, the waiter takes the gate and admits the
/// first piece of a multi-piece write, then finish() lands: the half is
/// reset, and no FIN follows the truncated write.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a1_finish_while_the_next_writer_is_mid_write_resets_instead_of_fin() {
    let s = Session::new();
    let mut outside = s.half(s.budget(STEP + 10, 256 * KIB, LONG_MS));
    settled(outside.write(STEP + 10))
        .await
        .expect("fills the session");
    let mut g = Gated::new(&s, s.budget(STEP + 10, 256 * KIB, LONG_MS));
    let holder = g.write(10, 1);
    s.wait_until("the holder waits for room", |s| s.line_len() == 1)
        .await;
    let handle = Arc::clone(&g.handle);
    let mut waiter: Pinned<'_> =
        Box::pin(async move { handle.write_bytes(vec![2; 3 * STEP as usize]).await });
    assert!(poll_once(waiter.as_mut()).is_none(), "queued on the gate");
    drop(outside.chunk());
    settled(holder).await.expect("the holder completes");
    let ready = drive(&mut waiter, || {
        s.matching_queued() == Some(STEP + 10) && s.line_len() == 1
    })
    .await;
    assert!(
        ready.is_none(),
        "the waiter admitted a step and waits for more"
    );
    g.handle.finish().expect("finish");
    let outcome = drive(&mut waiter, || false).await.expect("settles");
    assert_eq!(outcome.unwrap_err().to_string(), "E_STREAM_RESET");
    assert_eq!(
        g.seen(),
        vec![Seen::Data(1, 10), Seen::Data(2, STEP as usize)],
        "a reset, never a FIN after the prefix"
    );
    assert_eq!(g.state.abort.code(), Some(0));
}

/// The writer's exit and a sync finish() race from two threads, thousands of
/// times: exactly one FIN each round, never before the data.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_writers_exit_racing_finish_queues_exactly_one_fin() {
    for round in 0..3000u32 {
        let s = Session::new();
        let mut g = Gated::new(&s, s.budget(1 << 30, 1 << 30, LONG_MS));
        let write = g.write(10, 1);
        let handle = Arc::clone(&g.handle);
        let finisher = tokio::task::spawn_blocking(move || {
            for _ in 0..(round % 128) {
                std::hint::spin_loop();
            }
            handle.finish().expect("finish");
        });
        let outcome = settled(write).await;
        tokio::time::timeout(BOUND, finisher)
            .await
            .expect("finisher deadline")
            .expect("finisher");
        s.wait_until("the FIN is queued", |_| {
            g.rx.len() >= if outcome.is_ok() { 2 } else { 1 }
        })
        .await;
        let seen = g.seen();
        let expected = if outcome.is_ok() {
            vec![Seen::Data(1, 10), Seen::Finish]
        } else {
            vec![Seen::Finish]
        };
        assert_eq!(seen, expected, "round {round}: {outcome:?}");
    }
}

impl Session {
    /// `(stream_write_wait_count, stream_write_timeout_count)`; the session
    /// and the server count the same writes.
    fn write_counts(&self) -> (u64, u64) {
        let session = (
            self.session.stream_write_wait_count.load(Ordering::SeqCst),
            self.session
                .stream_write_timeout_count
                .load(Ordering::SeqCst),
        );
        let server = (
            self.server.stream_write_wait_count.load(Ordering::SeqCst),
            self.server
                .stream_write_timeout_count
                .load(Ordering::SeqCst),
        );
        assert_eq!(session, server, "session and server count the same writes");
        session
    }
}

fn timed_out(outcome: &std::result::Result<(), String>) -> bool {
    outcome
        .as_ref()
        .is_err_and(|e| e == "E_BACKPRESSURE_TIMEOUT")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_write_admitted_at_once_counts_no_wait() {
    let s = Session::new();
    let half = s.half(s.budget(1 << 20, 256 * KIB, LONG_MS));
    settled(half.write(100 * KIB)).await.expect("admitted");
    settled(half.write(10)).await.expect("admitted");
    assert_eq!(s.write_counts(), (0, 0));
}

/// A write larger than its stream's room waits for every piece after the
/// first: it counts one wait, however many times it parks.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_write_counts_one_wait_however_many_pieces_wait() {
    let s = Session::new();
    let half = s.half(s.budget(1 << 20, 2 * STEP, LONG_MS));
    let Half { handle, rx } = half;
    let drained = drain(rx, Duration::from_millis(40));
    let half = Half {
        handle,
        rx: mpsc::channel(1).1,
    };
    settled(half.write(8 * STEP)).await.expect("admitted");
    assert_eq!(s.write_counts(), (1, 0));
    settled(half.write(8 * STEP)).await.expect("admitted");
    assert_eq!(s.write_counts(), (2, 0));
    drop(half);
    let sizes = tokio::time::timeout(BOUND, drained)
        .await
        .expect("drained")
        .expect("drain");
    assert_eq!(sizes.iter().sum::<u64>(), 16 * STEP);
}

/// A write waiting for its half's gate counts once, although it parks for
/// send bytes again once it holds the gate.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_write_waiting_for_the_gate_and_then_for_bytes_counts_one_wait() {
    let s = Session::new();
    let g = Gated::new(&s, s.budget(STEP, 256 * KIB, LONG_MS));
    let Gated { handle, rx, .. } = g;
    let write = |fill: u8| {
        let handle = Arc::clone(&handle);
        tokio::spawn(async move {
            handle
                .write_bytes(vec![fill; 4 * STEP as usize])
                .await
                .map_err(|e| e.to_string())
        })
    };
    let first = write(1);
    s.wait_until("the first write waits for room", |s| s.line_len() == 1)
        .await;
    let second = write(2);
    waiting_write(&s, &second, 2).await;
    assert_eq!(s.write_counts(), (2, 0), "both wait, each counted at once");
    let drained = drain(rx, Duration::from_millis(5));
    settled(first).await.expect("first");
    settled(second).await.expect("second");
    assert_eq!(s.write_counts(), (2, 0));
    drop(handle);
    let sizes = tokio::time::timeout(BOUND, drained)
        .await
        .expect("drained")
        .expect("drain");
    assert_eq!(sizes.iter().sum::<u64>(), 8 * STEP);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_write_that_times_out_waiting_for_bytes_counts_a_wait_and_a_timeout() {
    let s = Session::new();
    let mut half = s.half(s.budget(1 << 20, STEP, 300));
    settled(half.write(STEP)).await.expect("fills the stream");
    let held = half.chunk();
    let outcome = settled(half.write(10)).await;
    assert!(timed_out(&outcome), "{outcome:?}");
    assert_eq!(s.write_counts(), (1, 1));
    drop(held);
}

/// The waiter behind a write that times out after a prefix fails with that
/// write's error, as does every later write: one timeout, not three. The
/// waiter starts 100 ms after the first write parks, so its own deadline is
/// 100 ms after the first write's.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_write_reporting_an_earlier_writes_timeout_counts_no_timeout() {
    let s = Session::new();
    let g = Gated::new(&s, s.budget(STEP, 256 * KIB, 300));
    let first = g.write(3 * STEP, 1);
    s.wait_until("one step went in and the rest waits", |s| {
        s.matching_queued() == Some(STEP) && s.line_len() == 1
    })
    .await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    let waiter = g.write(10, 2);
    waiting_write(&s, &waiter, 2).await;
    assert!(timed_out(&settled(first).await));
    let outcome = settled(waiter).await;
    assert!(timed_out(&outcome), "{outcome:?}");
    let outcome = settled(g.write(10, 3)).await;
    assert!(timed_out(&outcome), "{outcome:?}");
    assert_eq!(s.write_counts(), (2, 1));
}

/// A write that waits at the gate past its own deadline, behind a write
/// that keeps making progress, times out on its own.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_write_timing_out_at_the_gate_counts_a_wait_and_a_timeout() {
    let s = Session::new();
    let g = Gated::new(&s, s.budget(STEP, 256 * KIB, 300));
    let Gated { handle, rx, .. } = g;
    let long = {
        let handle = Arc::clone(&handle);
        tokio::spawn(async move {
            handle
                .write_bytes(vec![1; 8 * STEP as usize])
                .await
                .map_err(|e| e.to_string())
        })
    };
    s.wait_until("the long write waits for room", |s| s.line_len() == 1)
        .await;
    let waiter = {
        let handle = Arc::clone(&handle);
        tokio::spawn(async move {
            handle
                .write_bytes(vec![2; 10])
                .await
                .map_err(|e| e.to_string())
        })
    };
    let drained = drain(rx, Duration::from_millis(100));
    assert!(timed_out(&settled(waiter).await));
    settled(long).await.expect("the long write completes");
    assert_eq!(s.write_counts(), (2, 1));
    drop(handle);
    let sizes = tokio::time::timeout(BOUND, drained)
        .await
        .expect("drain completes after releasing the handle")
        .expect("drain task succeeded");
    assert_eq!(sizes, vec![STEP; 8], "only the progressing writer enqueues");
}

/// A full command queue makes a write wait like a full budget does, and its
/// expiry there is the write's own timeout.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_write_waiting_for_a_full_command_queue_counts_a_wait_and_its_timeout() {
    let s = Session::new();
    let half = s.half(s.budget(1 << 30, 8 << 20, 300));
    for _ in 0..STREAM_CHANNEL_CAPACITY {
        settled(half.write(10)).await.expect("queued");
    }
    assert_eq!(s.write_counts(), (0, 0), "a queue with room is no wait");
    let outcome = settled(half.write(10)).await;
    assert!(timed_out(&outcome), "{outcome:?}");
    assert_eq!(s.write_counts(), (1, 1));
}

#[test]
fn polling_send_counters_requires_both_observations_to_agree() {
    let s = Session::new();
    assert_eq!(s.matching_queued(), Some(0));
    s.session.queued_bytes_send.store(STEP, Ordering::SeqCst);
    assert_eq!(s.matching_queued(), None, "unfinished global reservation");
    s.server
        .queued_bytes_global_send
        .store(STEP, Ordering::SeqCst);
    assert_eq!(s.matching_queued(), Some(STEP));
    s.session.queued_bytes_send.store(0, Ordering::SeqCst);
    assert_eq!(s.matching_queued(), None, "unfinished global release");
    s.server.queued_bytes_global_send.store(0, Ordering::SeqCst);
    assert_eq!(s.matching_queued(), Some(0));
}

#[tokio::test(start_paused = true)]
async fn a1_finish_between_holder_and_waiter_the_waiter_past_its_deadline_safety() {
    let s = Session::new();
    let mut state = WriteState::new(BridgeRuntime::Server { owner: 0 });
    Arc::get_mut(&mut state).unwrap().fixture_runtime = Some(tokio::runtime::Handle::current());
    let (tx, mut rx) = mpsc::channel(1);
    let handle = ClientUniSendHandle::new_with_budget_and_slot(
        tx,
        Some(s.budget(1024, 1024, 50)),
        Some(Arc::clone(&state)),
    );
    handle.write_bytes(vec![0]).await.unwrap();
    let mut holder = Box::pin(handle.write_bytes(vec![1; 10]));
    assert!(poll_once(holder.as_mut()).is_none());
    let mut waiter = Box::pin(handle.write_bytes(vec![2; 10]));
    assert!(poll_once(waiter.as_mut()).is_none());
    assert_eq!(s.write_counts(), (2, 0));
    assert!(matches!(rx.try_recv(), Ok(StreamCmd::Data(c)) if c.as_bytes() == [0]));
    poll_once(holder.as_mut()).expect("holder exits").unwrap();
    drop(holder);
    tokio::time::advance(Duration::from_millis(100)).await;
    handle.finish().unwrap();
    // The biased gate select observes finish before the already elapsed timer.
    assert_eq!(
        poll_once(waiter.as_mut())
            .expect("ended")
            .unwrap_err()
            .to_string(),
        "E_STREAM_RESET"
    );
    drop(waiter);
    drop(handle);
    assert!(matches!(rx.try_recv(), Ok(StreamCmd::Data(c)) if c.as_bytes() == [1; 10]));
    assert!(matches!(
        tokio::time::timeout(BOUND, rx.recv()).await.unwrap(),
        Some(StreamCmd::Finish)
    ));
    assert!(
        tokio::time::timeout(BOUND, rx.recv())
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(state.abort.code(), None);
    assert!(state.gate.is_free());
    assert_eq!(s.queued(), 0);
}

#[tokio::test(start_paused = true)]
async fn a_gate_waiter_fails_at_its_own_deadline_safety() {
    let s = Session::new();
    let Gated {
        handle,
        mut rx,
        state,
    } = Gated::new(&s, s.budget(STEP, 256 * KIB, 300));
    let mut holder = Box::pin(handle.write_bytes(vec![1; 8 * STEP as usize]));
    assert!(poll_once(holder.as_mut()).is_none());
    assert_eq!(s.line_len(), 1);
    let mut waiter = Box::pin(handle.write_bytes(vec![2; 10]));
    for _ in 0..2 {
        assert!(poll_once(waiter.as_mut()).is_none());
        tokio::time::advance(Duration::from_millis(100)).await;
        assert!(
            matches!(rx.try_recv(), Ok(StreamCmd::Data(c)) if c.as_bytes().len() == STEP as usize && c.as_bytes().iter().all(|&byte| byte == 1))
        );
        assert!(poll_once(holder.as_mut()).is_none());
    }
    assert!(poll_once(waiter.as_mut()).is_none());
    assert_eq!(s.write_counts(), (2, 0));
    tokio::time::advance(Duration::from_millis(101)).await;
    assert_eq!(
        tokio::time::timeout(BOUND, waiter)
            .await
            .unwrap()
            .unwrap_err()
            .to_string(),
        "E_BACKPRESSURE_TIMEOUT"
    );
    assert!(!state.gate.is_free());
    for piece in 3..=8 {
        assert!(
            matches!(rx.try_recv(), Ok(StreamCmd::Data(c)) if c.as_bytes().len() == STEP as usize && c.as_bytes().iter().all(|&byte| byte == 1))
        );
        if piece < 7 {
            assert!(poll_once(holder.as_mut()).is_none());
        } else if piece == 7 {
            poll_once(holder.as_mut()).expect("last piece").unwrap();
        }
    }
    drop(holder);
    drop(handle);
    assert!(matches!(
        rx.try_recv(),
        Err(mpsc::error::TryRecvError::Disconnected)
    ));
    assert_eq!(s.write_counts(), (2, 1));
    assert_eq!(state.abort.code(), None);
    assert!(state.gate.is_free());
    assert_eq!((s.queued(), s.line_len()), (0, 0));
}

/// The gate waiter times out while the long write, admitted a step at a time,
/// lives past the same 300 ms: each admitted step restarts its deadline.
#[tokio::test(start_paused = true)]
async fn a_write_timing_out_at_the_gate_counts_a_wait_and_a_timeout_safety() {
    let s = Session::new();
    let Gated {
        handle,
        mut rx,
        state,
    } = Gated::new(&s, s.budget(STEP, 256 * KIB, 300));
    let mut take_step = || match rx.try_recv() {
        Ok(StreamCmd::Data(c)) => {
            assert_eq!(c.as_bytes(), [1; STEP as usize], "only the long write");
        }
        _ => panic!("one step of the long write"),
    };
    assert_eq!(s.write_counts(), (0, 0));
    let mut long = Box::pin(handle.write_bytes(vec![1; 8 * STEP as usize]));
    assert!(poll_once(long.as_mut()).is_none());
    assert_eq!((s.write_counts(), s.line_len()), ((1, 0), 1));
    let mut waiter = Box::pin(handle.write_bytes(vec![2; 10]));
    assert!(poll_once(waiter.as_mut()).is_none());
    assert_eq!(s.write_counts(), (2, 0), "the gate wait counts at once");
    // Every 100 ms the bridge gives one step back; at 300 ms the waiter is out.
    for step in 1..=7 {
        tokio::time::advance(Duration::from_millis(100)).await;
        if step == 3 {
            assert_eq!(
                poll_once(waiter.as_mut())
                    .expect("the waiter's deadline passed")
                    .unwrap_err()
                    .to_string(),
                "E_BACKPRESSURE_TIMEOUT"
            );
            assert!(!state.gate.is_free(), "the long write still holds it");
            assert_eq!(s.write_counts(), (2, 1), "one timeout");
        } else if step < 3 {
            assert!(poll_once(waiter.as_mut()).is_none());
        }
        take_step();
        let done = poll_once(long.as_mut());
        if step < 7 {
            assert!(done.is_none(), "the long write ended at step {step}");
        } else {
            done.expect("the last piece is in")
                .expect("the long write completes");
        }
    }
    take_step();
    assert_eq!(s.write_counts(), (2, 1));
    drop((long, waiter));
    drop(handle);
    assert!(matches!(
        rx.try_recv(),
        Err(mpsc::error::TryRecvError::Disconnected)
    ));
    assert_eq!(state.abort.code(), None);
    assert!(state.gate.is_free());
    assert_eq!((s.queued(), s.line_len()), (0, 0));
}

#[tokio::test(start_paused = true)]
async fn writes_racing_for_one_gate_never_interleave_or_stall_safety() {
    let s = Session::new();
    let Gated {
        handle,
        mut rx,
        state,
    } = Gated::new(&s, s.budget(STEP, 256 * KIB, 2000));
    let size = (STEP + 100) as usize;
    for order in [[1, 2, 3, 4], [4, 3, 2, 1]] {
        let mut writes = Vec::new();
        for fill in order {
            let writer = Arc::clone(&handle);
            let mut write = Box::pin(async move {
                writer
                    .write_bytes(vec![fill; size])
                    .await
                    .map_err(|e| e.to_string())
            });
            assert!(poll_once(write.as_mut()).is_none());
            writes.push(tokio::spawn(write));
        }
        assert!(!state.gate.is_free());
        assert_eq!(s.line_len(), 1);
        assert_eq!(rx.len(), 1);
        let mut bytes = Vec::new();
        while bytes.len() < 4 * size {
            let Some(StreamCmd::Data(chunk)) =
                tokio::time::timeout(BOUND, rx.recv()).await.unwrap()
            else {
                panic!("expected data");
            };
            assert!(!chunk.as_bytes().is_empty());
            bytes.extend_from_slice(chunk.as_bytes());
        }
        for write in writes {
            settled(write).await.unwrap();
        }
        assert_eq!(bytes.len(), 4 * size);
        let mut ids = Vec::new();
        for write in bytes.chunks_exact(size) {
            assert!(write.iter().all(|&b| b == write[0]));
            ids.push(write[0]);
        }
        ids.sort_unstable();
        assert_eq!(ids, [1, 2, 3, 4]);
        assert!(state.gate.is_free());
        assert_eq!((s.queued(), s.line_len()), (0, 0));
    }
    drop(handle);
    assert!(matches!(
        rx.try_recv(),
        Err(mpsc::error::TryRecvError::Disconnected)
    ));
}
