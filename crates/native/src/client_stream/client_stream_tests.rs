//! Unit tests for native stream handles, budgets, batching, and bridges.

#[test]
fn only_an_undelivered_untouched_send_half_is_aborted_on_drop() {
    use super::should_abort_undelivered_send as abort;
    assert!(abort(false, false, true));
    assert!(!abort(true, false, true), "delivered: keep quinn's FIN");
    assert!(!abort(false, true, true), "finished: nothing to abort");
    assert!(!abort(false, false, false), "send half already taken");
    assert!(!abort(true, true, false));
}

use super::*;
use crate::read_ownership::ReadOwnership;
use crate::stream_fault::StreamFault;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use tokio::sync::{mpsc, oneshot, Mutex as TokioMutex, Notify};

fn budget(stream_queued: &Arc<AtomicU64>) -> StreamBudget {
    StreamBudget {
        server_metrics: Arc::new(crate::server_metrics::ServerMetrics::default()),
        session_metrics: Arc::new(crate::session_registry::SessionMetrics::default()),
        stream_queued: Arc::clone(stream_queued),
        max_global: 1 << 20,
        max_session: 1 << 18,
        max_stream: 1 << 16,
        capacity_notify: StreamBudget::new_notify(),
        direction: BudgetDirection::Receive,
        backpressure_timeout_ms: 1000,
    }
}

// A buffered inbound chunk dropped on stream/session teardown must release
// its three-tier reservation — the stream half of the P0 leak.
#[test]
fn stream_chunk_drop_releases_all_tiers() {
    let stream_queued = Arc::new(AtomicU64::new(0));
    let b = budget(&stream_queued);
    assert!(b.try_reserve(400));
    assert_eq!(
        b.server_metrics.queued_bytes_global.load(Ordering::Relaxed),
        400
    );
    assert_eq!(b.session_metrics.queued_bytes.load(Ordering::Relaxed), 400);
    assert_eq!(stream_queued.load(Ordering::Relaxed), 400);

    let chunk = StreamChunk::new(vec![0u8; 400], Some(b.clone()), 400);
    drop(chunk);

    assert_eq!(
        b.server_metrics.queued_bytes_global.load(Ordering::Relaxed),
        0
    );
    assert_eq!(b.session_metrics.queued_bytes.load(Ordering::Relaxed), 0);
    assert_eq!(stream_queued.load(Ordering::Relaxed), 0);
}

// take() (dequeue path) yields the payload and still releases exactly once.
#[test]
fn stream_chunk_take_then_drop_releases_once() {
    let stream_queued = Arc::new(AtomicU64::new(0));
    let b = budget(&stream_queued);
    assert!(b.try_reserve(400));
    let chunk = StreamChunk::new(vec![9u8; 400], Some(b.clone()), 400);
    let data = chunk.take();
    assert_eq!(data.len(), 400);
    assert_eq!(data[0], 9);
    assert_eq!(
        b.server_metrics.queued_bytes_global.load(Ordering::Relaxed),
        0
    );
    assert_eq!(stream_queued.load(Ordering::Relaxed), 0);
}

// No budget configured → no reservation, no release, no panic.
#[test]
fn stream_chunk_without_budget_is_noop() {
    let chunk = StreamChunk::new(vec![1u8; 10], None, 0);
    drop(chunk);
}

// The crossing budget is reconciled against the per-stream receive window:
// a request above it can never be filled, and the floor stays at one byte
// so a batch can never park on a budget that fits nothing.
#[test]
fn batch_budget_is_clamped_to_the_stream_window() {
    let stream_queued = Arc::new(AtomicU64::new(0));
    let b = budget(&stream_queued);
    assert_eq!(b.max_stream, 1 << 16);
    assert_eq!(resolve_batch_budget(1 << 20, Some(&b)), 1 << 16);
    assert_eq!(resolve_batch_budget(4096, Some(&b)), 4096);
    assert_eq!(resolve_batch_budget(0, Some(&b)), 1);
    // Without a budget the addon's own ceiling is the only bound.
    assert_eq!(resolve_batch_budget(u32::MAX, None), STREAM_BATCH_MAX_BYTES);
    assert_eq!(resolve_batch_budget(0, None), 1);
}

// The follow-up reads in a batch take only what is already there.
#[test]
fn poll_once_takes_a_ready_future_and_leaves_a_pending_one() {
    assert_eq!(poll_once(std::future::ready(7u32)), Some(7));
    assert_eq!(poll_once(std::future::pending::<u32>()), None);
}

// The batch loop originally matched only `Some(Ok(Some(chunk)))` and let
// every other shape fall into one `break`, which silently discarded a
// consumed `Err`. Each shape now has to say what it means on its own.
#[test]
fn a_batch_poll_that_consumed_an_error_reports_it_as_terminal() {
    use wtransport::quinn::ReadError;

    assert!(matches!(classify_batch_poll(None), BatchStep::Stop));
    assert!(matches!(
        classify_batch_poll(Some(Ok(None))),
        BatchStep::Stop
    ));

    // The defect: a reset polled to completion is consumed, and quinn will
    // never report it again, so dropping it here is the truncation.
    let reset = ReadError::Reset(wtransport::quinn::VarInt::from_u32(42));
    assert!(matches!(
        classify_batch_poll(Some(Err(reset))),
        BatchStep::Terminal(StreamFault::PeerReset(42))
    ));
    assert!(matches!(
        classify_batch_poll(Some(Err(ReadError::ClosedStream))),
        BatchStep::Terminal(StreamFault::Code("E_SESSION_CLOSED"))
    ));
}

// Sticky in the direction quinn is not: once a batch has consumed a
// terminal event, every later read must report it rather than a clean EOF.
#[test]
fn the_terminal_latch_keeps_the_first_code_forever() {
    let latch = TerminalLatch::default();
    assert_eq!(latch.get(), None);
    latch.set(StreamFault::PeerReset(42));
    assert_eq!(latch.get(), Some(StreamFault::PeerReset(42)));
    // A later event cannot rewrite what the consumer is owed.
    latch.set(StreamFault::Code("E_SESSION_CLOSED"));
    assert_eq!(latch.get(), Some(StreamFault::PeerReset(42)));
    assert_eq!(latch.get(), Some(StreamFault::PeerReset(42)));
}

// Coalescing must not reorder, pad, or drop bytes, and every chunk's
// reservation must survive until the payload has been materialized.
#[test]
fn coalesced_chunks_concatenate_in_order_and_hold_reservations() {
    let stream_queued = Arc::new(AtomicU64::new(0));
    let b = budget(&stream_queued);
    assert!(b.try_reserve(3));
    assert!(b.try_reserve(2));
    let batch = CoalescedChunks::new(vec![
        StreamChunk::new(vec![1, 2, 3], Some(b.clone()), 3),
        StreamChunk::new_shared(bytes::Bytes::from_static(&[4, 5]), Some(b.clone()), 2),
    ]);
    assert_eq!(batch.len, 5);
    assert_eq!(stream_queued.load(Ordering::Relaxed), 5);

    let mut dst = vec![0u8; batch.len];
    batch.copy_to(&mut dst);
    assert_eq!(dst, vec![1, 2, 3, 4, 5]);
    assert_eq!(batch.to_contiguous(), vec![1, 2, 3, 4, 5]);
    // Still reserved: the bytes have not reached JavaScript yet.
    assert_eq!(stream_queued.load(Ordering::Relaxed), 5);

    drop(batch);
    assert_eq!(stream_queued.load(Ordering::Relaxed), 0);
    assert_eq!(b.session_metrics.queued_bytes.load(Ordering::Relaxed), 0);
}

// Park for the first chunk, then take only what is queued — and never
// consume the channel's terminal state while doing it.
#[tokio::test(flavor = "current_thread")]
async fn bridge_batch_coalesces_queued_chunks_and_leaves_eof_behind() {
    let (tx, read_rx) = mpsc::channel::<StreamChunk>(STREAM_CHANNEL_CAPACITY);
    for chunk in [vec![1u8; 100], vec![2u8; 100], vec![3u8; 100]] {
        tx.send(StreamChunk::new(chunk, None, 0)).await.unwrap();
    }
    drop(tx);
    let handle = ClientUniRecvHandle::new(read_rx, oneshot::channel::<u32>().0);

    let first = handle
        .read_batch_inner(4096)
        .await
        .expect("batch read")
        .expect("data");
    assert_eq!(first.len, 300);

    // The closed channel was observed by try_recv but not consumed: EOF is
    // still there to be delivered as its own event.
    assert!(handle.read_batch_inner(4096).await.expect("eof").is_none());
}

// A budget smaller than what is queued splits the burst across crossings
// instead of overshooting it.
#[tokio::test(flavor = "current_thread")]
async fn bridge_batch_stops_at_the_byte_budget() {
    let (tx, read_rx) = mpsc::channel::<StreamChunk>(STREAM_CHANNEL_CAPACITY);
    for _ in 0..4 {
        tx.send(StreamChunk::new(vec![7u8; 100], None, 0))
            .await
            .unwrap();
    }
    let handle = ClientUniRecvHandle::new(read_rx, oneshot::channel::<u32>().0);

    let first = handle
        .read_batch_inner(150)
        .await
        .expect("batch read")
        .expect("data");
    assert_eq!(
        first.len, 200,
        "the chunk that crosses the budget completes"
    );
    let second = handle
        .read_batch_inner(150)
        .await
        .expect("batch read")
        .expect("data");
    assert_eq!(second.len, 200);
    drop(tx);
    assert!(handle.read_batch_inner(150).await.expect("eof").is_none());
}

fn deferred_config() -> DeferredStreamBudgetConfig {
    DeferredStreamBudgetConfig::new(
        Arc::new(crate::server_metrics::ServerMetrics::default()),
        Arc::new(crate::session_registry::SessionMetrics::default()),
        1 << 20,
        1 << 18,
        1 << 16,
        1000,
    )
}

#[test]
fn write_pieces_splits_only_what_the_budget_cannot_reserve() {
    let budget = deferred_config().materialize();
    assert_eq!(budget.max_reservation(), 1 << 16);
    let pieces = write_pieces((0..200_000u32).map(|i| i as u8).collect(), Some(&budget));
    assert_eq!(
        pieces.iter().map(Vec::len).collect::<Vec<_>>(),
        vec![65_536, 65_536, 65_536, 3_392]
    );
    assert_eq!(
        pieces.concat(),
        (0..200_000u32).map(|i| i as u8).collect::<Vec<_>>()
    );
    assert_eq!(write_pieces(vec![1; 65_536], Some(&budget)).len(), 1);
    assert_eq!(
        write_pieces(vec![1; 1 << 20], None).len(),
        1,
        "no budget, no split"
    );
}

/// A write larger than maxQueuedBytesPerStream used to park on a
/// reservation that could never succeed until E_BACKPRESSURE_TIMEOUT.
#[tokio::test(flavor = "current_thread")]
async fn a_write_larger_than_the_stream_budget_is_queued_in_order() {
    let (write_tx, mut write_rx) = mpsc::channel::<StreamCmd>(STREAM_CHANNEL_CAPACITY);
    let (_read_tx, read_rx) = mpsc::channel::<StreamChunk>(STREAM_CHANNEL_CAPACITY);
    let (stop_tx, _stop_rx) = oneshot::channel::<u32>();
    let handle = ClientBidiStreamHandle::new(read_rx, write_tx, stop_tx);
    *handle.deferred_budget.lock().unwrap() = Some(deferred_config());
    let payload: Vec<u8> = (0..300_000u32).map(|i| (i % 251) as u8).collect();

    let drain = tokio::spawn(async move {
        let mut got = Vec::new();
        while got.len() < 300_000 {
            match write_rx.recv().await {
                Some(StreamCmd::Data(chunk)) => {
                    let bytes = chunk.take();
                    assert!(bytes.len() <= 1 << 16);
                    got.extend_from_slice(&bytes);
                }
                Some(_) => {}
                None => break,
            }
        }
        got
    });
    handle
        .write_bytes(payload.clone())
        .await
        .expect("an oversized write must be queued, not timed out");
    assert_eq!(drain.await.expect("drain"), payload);
}

/// An accepted stream that is only ever written to (push-style server) must
/// still install its byte budget: the deferred config is otherwise dropped
/// on the floor and the documented queue limits go unenforced.
#[tokio::test(flavor = "current_thread")]
async fn write_path_materializes_deferred_budget() {
    let (write_tx, _write_rx) = mpsc::channel::<StreamCmd>(STREAM_CHANNEL_CAPACITY);
    let (_read_tx, read_rx) = mpsc::channel::<StreamChunk>(STREAM_CHANNEL_CAPACITY);
    let (stop_tx, _stop_rx) = oneshot::channel::<u32>();
    let handle = ClientBidiStreamHandle::new(read_rx, write_tx, stop_tx);
    *handle.deferred_budget.lock().unwrap() = Some(deferred_config());

    handle
        .write_bytes(vec![7u8; 128])
        .await
        .expect("write must succeed");

    let installed = handle.budget.lock().unwrap().clone();
    let installed = installed.expect("write path must materialize the deferred budget");
    assert!(
        handle.deferred_budget.lock().unwrap().is_none(),
        "deferred config must be consumed exactly once"
    );
    // Writes are accounted on the send side of the materialized budget;
    // the receive side stays empty for the peer's data.
    let send = handle
        .send_budget
        .lock()
        .unwrap()
        .clone()
        .expect("write path must derive the send budget");
    assert_eq!(send.direction, BudgetDirection::Send);
    assert_eq!(send.stream_queued.load(Ordering::Relaxed), 128);
    assert_eq!(
        send.server_metrics
            .queued_bytes_global_send
            .load(Ordering::Relaxed),
        128
    );
    assert_eq!(
        send.session_metrics
            .queued_bytes_send
            .load(Ordering::Relaxed),
        128
    );
    assert_eq!(installed.stream_queued.load(Ordering::Relaxed), 0);
    assert_eq!(
        installed
            .server_metrics
            .queued_bytes_global
            .load(Ordering::Relaxed),
        0
    );
    assert_eq!(
        installed
            .session_metrics
            .queued_bytes
            .load(Ordering::Relaxed),
        0
    );
}

/// Repeated writes must accumulate against the same materialized budget
/// rather than minting a fresh (empty) one per call.
#[tokio::test(flavor = "current_thread")]
async fn repeated_writes_share_one_materialized_budget() {
    let (write_tx, _write_rx) = mpsc::channel::<StreamCmd>(STREAM_CHANNEL_CAPACITY);
    let (_read_tx, read_rx) = mpsc::channel::<StreamChunk>(STREAM_CHANNEL_CAPACITY);
    let (stop_tx, _stop_rx) = oneshot::channel::<u32>();
    let handle = ClientBidiStreamHandle::new(read_rx, write_tx, stop_tx);
    *handle.deferred_budget.lock().unwrap() = Some(deferred_config());

    for _ in 0..3 {
        handle
            .write_bytes(vec![1u8; 64])
            .await
            .expect("write must succeed");
    }

    let send = handle.send_budget.lock().unwrap().clone().expect("budget");
    assert_eq!(send.stream_queued.load(Ordering::Relaxed), 192);
}

/// The bidi stall: with one shared budget, queued writes filled it and the
/// receive side could no longer reserve. Each side must have its own room.
#[test]
fn a_full_receive_side_leaves_the_send_side_its_own_room() {
    let stream_queued = Arc::new(AtomicU64::new(0));
    let recv = budget(&stream_queued);
    let send = recv.for_send();
    let full = recv.max_reservation();
    assert!(recv.try_reserve(full), "receive side fills its share");
    assert!(!recv.try_reserve(1), "receive side is full");
    assert!(send.try_reserve(full), "send side still has its own share");
    assert!(!send.try_reserve(1), "send side is full");
    recv.release(full);
    assert!(
        recv.try_reserve(1),
        "a receive release frees only receive room"
    );
    assert!(!send.try_reserve(1));
    send.release(full);
    recv.release(1);
    assert_eq!(
        recv.server_metrics
            .queued_bytes_global
            .load(Ordering::Relaxed),
        0
    );
    assert_eq!(
        recv.server_metrics
            .queued_bytes_global_send
            .load(Ordering::Relaxed),
        0
    );
}

/// Each direction may use half of the session and global caps and the
/// whole per-stream cap, so the total stays the configured cap.
#[test]
fn each_direction_gets_half_the_session_and_global_caps() {
    let stream_queued = Arc::new(AtomicU64::new(0));
    let mut b = budget(&stream_queued);
    b.max_stream = 1 << 30;
    assert_eq!(
        b.max_reservation(),
        (b.max_session / 2).min(b.max_global / 2)
    );
    b.max_session = 1 << 30;
    b.max_global = 1 << 30;
    b.max_stream = 1000;
    assert_eq!(
        b.max_reservation(),
        1000,
        "the per-stream cap is not halved"
    );
}

#[test]
fn recv_bridge_oversized_chunk_guard_matches_budget_limit() {
    let stream_queued = Arc::new(AtomicU64::new(0));
    let b = budget(&stream_queued);
    assert!(
        should_reset_on_oversized_chunk(b.max_stream + 1, &Some(b.clone())),
        "chunks above max_stream must request stream reset"
    );
    assert!(
        !should_reset_on_oversized_chunk(b.max_stream, &Some(b.clone())),
        "chunks at max_stream must be buffered"
    );
    assert!(
        !should_reset_on_oversized_chunk(b.max_stream + 1, &None),
        "chunks without a budget must not trigger the oversized guard"
    );
}

// ----- write deadline and out-of-band reset -----------------------------

fn send_budget(timeout_ms: u64, max_stream: u64) -> StreamBudget {
    StreamBudget {
        server_metrics: Arc::new(crate::server_metrics::ServerMetrics::default()),
        session_metrics: Arc::new(crate::session_registry::SessionMetrics::default()),
        stream_queued: Arc::new(AtomicU64::new(0)),
        max_global: 1 << 30,
        max_session: 1 << 30,
        max_stream,
        capacity_notify: StreamBudget::new_notify(),
        direction: BudgetDirection::Receive,
        backpressure_timeout_ms: timeout_ms,
    }
}

fn queued_send_bytes(b: &StreamBudget) -> (u64, u64) {
    (
        b.server_metrics
            .queued_bytes_global_send
            .load(Ordering::Relaxed),
        b.session_metrics.queued_bytes_send.load(Ordering::Relaxed),
    )
}

/// A command queue filled to capacity with nobody draining it: the test
/// double for a write bridge parked on QUIC flow control.
fn parked_bridge_queue() -> (mpsc::Sender<StreamCmd>, mpsc::Receiver<StreamCmd>) {
    let (tx, rx) = mpsc::channel::<StreamCmd>(STREAM_CHANNEL_CAPACITY);
    for _ in 0..STREAM_CHANNEL_CAPACITY {
        tx.try_send(StreamCmd::Data(StreamChunk::new(vec![0u8; 8], None, 0)))
            .map_err(|_| ())
            .expect("fill the queue");
    }
    (tx, rx)
}

#[tokio::test(flavor = "current_thread")]
async fn a_write_behind_a_full_command_queue_fails_at_the_deadline_and_releases_its_bytes() {
    let b = send_budget(200, 1 << 20);
    let (tx, _rx) = parked_bridge_queue();
    let handle = ClientUniSendHandle::new_with_budget(tx, Some(b.clone()));

    let started = tokio::time::Instant::now();
    let outcome = tokio::time::timeout(
        std::time::Duration::from_millis(1500),
        handle.write_bytes(vec![1u8; 512]),
    )
    .await
    .expect("the write must fail at its deadline, not pend until the session ends");
    assert!(outcome
        .expect_err("queue is full")
        .reason
        .starts_with("E_BACKPRESSURE_TIMEOUT"),);
    assert!(started.elapsed() < std::time::Duration::from_millis(1000));
    assert_eq!(queued_send_bytes(&b), (0, 0), "the reservation is released");
}

#[tokio::test(flavor = "current_thread")]
async fn a_bidi_write_behind_a_full_command_queue_fails_at_the_deadline() {
    let (tx, _rx) = parked_bridge_queue();
    let (_read_tx, read_rx) = mpsc::channel::<StreamChunk>(STREAM_CHANNEL_CAPACITY);
    let (stop_tx, _stop_rx) = oneshot::channel::<u32>();
    let handle = ClientBidiStreamHandle::new(read_rx, tx, stop_tx);
    *handle.deferred_budget.lock().unwrap() = Some(DeferredStreamBudgetConfig::new(
        Arc::new(crate::server_metrics::ServerMetrics::default()),
        Arc::new(crate::session_registry::SessionMetrics::default()),
        1 << 30,
        1 << 30,
        1 << 20,
        200,
    ));

    let outcome = tokio::time::timeout(
        std::time::Duration::from_millis(1500),
        handle.write_bytes(vec![1u8; 512]),
    )
    .await
    .expect("the write must fail at its deadline, not pend");
    assert!(outcome
        .expect_err("queue is full")
        .reason
        .starts_with("E_BACKPRESSURE_TIMEOUT"),);
    let send = handle.send_budget.lock().unwrap().clone().expect("budget");
    assert_eq!(queued_send_bytes(&send), (0, 0));
    assert_eq!(send.stream_queued.load(Ordering::Relaxed), 0);
}

#[tokio::test(flavor = "current_thread")]
async fn finish_wait_behind_a_full_command_queue_fails_at_the_deadline() {
    let b = send_budget(200, 1 << 20);
    let (tx, _rx) = parked_bridge_queue();
    let handle = ClientUniSendHandle::new_with_budget(tx, Some(b));

    let outcome = tokio::time::timeout(
        std::time::Duration::from_millis(1500),
        handle.finish_wait_inner(),
    )
    .await
    .expect("finishWait must be bounded");
    assert!(outcome
        .expect_err("queue is full")
        .reason
        .starts_with("E_BACKPRESSURE_TIMEOUT"),);
    // The stream stays resettable: reset is out of band and never queues.
    handle.reset(5).expect("reset after a timed-out finish");
}

struct Loopback {
    client: wtransport::Connection,
    server: wtransport::Connection,
    _client_endpoint: wtransport::Endpoint<wtransport::endpoint::endpoint_side::Client>,
    _server_endpoint: wtransport::Endpoint<wtransport::endpoint::endpoint_side::Server>,
}

async fn loopback_pair() -> Loopback {
    use wtransport::{ClientConfig, Endpoint, Identity, ServerConfig};
    let identity = Identity::self_signed(["localhost", "127.0.0.1"]).expect("identity");
    let server_endpoint = Endpoint::server(
        ServerConfig::builder()
            .with_bind_default(0)
            .with_identity(identity)
            .build(),
    )
    .expect("server endpoint");
    let port = server_endpoint.local_addr().expect("addr").port();
    let accept = tokio::spawn(async move {
        let request = server_endpoint.accept().await.await.expect("incoming");
        let session = request.accept().await.expect("session");
        (server_endpoint, session)
    });
    let client_endpoint = Endpoint::client(
        ClientConfig::builder()
            .with_bind_default()
            .with_no_cert_validation()
            .build(),
    )
    .expect("client endpoint");
    let client = tokio::time::timeout(
        std::time::Duration::from_secs(10),
        client_endpoint.connect(format!("https://127.0.0.1:{port}")),
    )
    .await
    .expect("connect in time")
    .expect("connect");
    let (server_endpoint, server) = accept.await.expect("accept task");
    Loopback {
        client,
        server,
        _client_endpoint: client_endpoint,
        _server_endpoint: server_endpoint,
    }
}

async fn open_uni_handle(lb: &Loopback, budget: &StreamBudget) -> Arc<ClientUniSendHandle> {
    let send = lb
        .client
        .open_uni()
        .await
        .expect("open")
        .await
        .expect("uni");
    let (tx, slot) = spawn_uni_send_bridge_on(&RUNTIME, send, None, Some(budget.clone()));
    Arc::new(ClientUniSendHandle::new_with_budget_and_slot(
        tx,
        Some(budget.clone()),
        slot,
    ))
}

/// Read until EOF or an error, within a bound.
async fn read_peer_to_end(
    recv: &mut wtransport::RecvStream,
) -> (Vec<u8>, std::result::Result<(), StreamFault>) {
    let mut got = Vec::new();
    let mut buf = vec![0u8; 16 * 1024];
    let outcome = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            match recv.read(&mut buf).await {
                Ok(Some(n)) => got.extend_from_slice(&buf[..n]),
                Ok(None) => return Ok(()),
                Err(e) => return Err(StreamFault::from_read(&e)),
            }
        }
    })
    .await
    .expect("the peer must see EOF or a reset within 5s");
    (got, outcome)
}

async fn wait_until(what: &str, mut check: impl FnMut() -> bool) {
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(3);
    while !check() {
        assert!(tokio::time::Instant::now() < deadline, "timed out: {what}");
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
}

type ServerSlot = (
    Arc<crate::server_metrics::ServerMetrics>,
    Arc<crate::session_registry::SessionMetrics>,
);

fn server_slot(bidi: bool) -> (ServerSlot, StreamGuard) {
    let metrics = Arc::new(crate::server_metrics::ServerMetrics::default());
    let session = Arc::new(crate::session_registry::SessionMetrics::default());
    let counter = if bidi {
        &session.streams_bidi_active
    } else {
        &session.streams_uni_active
    };
    assert!(metrics.try_admit_stream_with_session(counter, 8, 8));
    let guard = StreamGuard::server(Arc::clone(&metrics), Arc::clone(&session), bidi, None);
    ((metrics, session), guard)
}

async fn deferred_server_bidi(lb: &Loopback) -> (ServerSlot, ClientBidiStreamHandle) {
    let (send, recv) = lb
        .server
        .open_bi()
        .await
        .expect("open")
        .await
        .expect("bidi");
    let (slot, guard) = server_slot(true);
    let handle = ClientBidiStreamHandle::new_deferred(recv, send, guard, None);
    (slot, handle)
}

fn abandoned(slot: &ServerSlot) -> u64 {
    slot.0.streams_abandoned.load(Ordering::Relaxed)
}

async fn slot_released(slot: &ServerSlot) {
    wait_until("the stream slot is released", || {
        slot.0.streams_active.load(Ordering::Relaxed) == 0
    })
    .await;
    assert_eq!(slot.1.streams_active(), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_delivered_stream_dropped_untouched_is_counted_as_abandoned() {
    let lb = loopback_pair().await;
    let (slot, handle) = deferred_server_bidi(&lb).await;
    handle.mark_delivered();
    assert_eq!(slot.0.streams_active.load(Ordering::Relaxed), 1);
    drop(handle);
    slot_released(&slot).await;
    assert_eq!(abandoned(&slot), 1);
    assert_eq!(slot.1.streams_abandoned.load(Ordering::Relaxed), 1);
}

#[test]
fn a_client_slot_counts_an_abandoned_stream_on_its_session() {
    let metrics = Arc::new(crate::client::ClientMetrics::default());
    for (abandon, expected) in [(false, 0), (true, 1)] {
        assert!(metrics.try_admit_stream(true, 1));
        let mut guard = StreamGuard::client(Arc::clone(&metrics), true);
        if abandon {
            guard.mark_abandoned();
        }
        drop(guard);
        assert_eq!(metrics.streams_active.load(Ordering::Relaxed), 0);
        assert_eq!(metrics.streams_abandoned.load(Ordering::Relaxed), expected);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn streams_the_application_dealt_with_are_not_counted_as_abandoned() {
    let lb = loopback_pair().await;

    // Never handed to JS: dropped from the accept queue, not by the app.
    let (slot, handle) = deferred_server_bidi(&lb).await;
    drop(handle);
    slot_released(&slot).await;
    assert_eq!(abandoned(&slot), 0, "undelivered");

    let (slot, handle) = deferred_server_bidi(&lb).await;
    handle.mark_delivered();
    handle.dispose().expect("dispose");
    slot_released(&slot).await;
    drop(handle);
    assert_eq!(abandoned(&slot), 0, "disposed");

    let (slot, handle) = deferred_server_bidi(&lb).await;
    handle.mark_delivered();
    handle.stop_sending(3).expect("stopSending");
    slot_released(&slot).await;
    drop(handle);
    assert_eq!(abandoned(&slot), 0, "stopped");
}

/// A create call that loses its caller (the session closing under it)
/// drops the handle before JS ever sees it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_created_stream_dropped_before_delivery_is_not_counted_as_abandoned() {
    let lb = loopback_pair().await;

    let (send, recv) = lb
        .server
        .open_bi()
        .await
        .expect("open")
        .await
        .expect("bidi");
    let (slot, guard) = server_slot(true);
    let handle = ClientBidiStreamHandle::new_deferred_with_budget(
        recv,
        send,
        guard,
        send_budget(10_000, 1 << 20),
        BridgeRuntime::Server,
    )
    .pending_delivery();
    drop(handle);
    slot_released(&slot).await;
    assert_eq!(abandoned(&slot), 0, "bidi");

    let b = send_budget(10_000, 1 << 20);
    let send = lb
        .server
        .open_uni()
        .await
        .expect("open")
        .await
        .expect("uni");
    let (slot, mut guard) = server_slot(false);
    let watch = guard.abandoned_watch();
    let (tx, error_slot) = spawn_uni_send_bridge_on(&RUNTIME, send, Some(guard), Some(b.clone()));
    let handle =
        ClientUniSendHandle::new_with_budget_and_slot(tx, Some(b), error_slot).watching_slot(watch);
    drop(handle);
    slot_released(&slot).await;
    assert_eq!(abandoned(&slot), 0, "uni");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stream_dropped_while_its_read_bridge_runs_is_counted_as_abandoned() {
    let lb = loopback_pair().await;
    let (slot, handle) = deferred_server_bidi(&lb).await;
    handle.mark_delivered();
    handle.ensure_deferred_read_bridge().await.expect("bridge");
    // The peer never finishes, so only dropping the handle ends the bridge.
    assert_eq!(slot.0.streams_active.load(Ordering::Relaxed), 1);
    drop(handle);
    slot_released(&slot).await;
    assert_eq!(abandoned(&slot), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stream_whose_bridge_reached_the_end_is_not_counted_as_abandoned() {
    let lb = loopback_pair().await;
    let accept = {
        let client = lb.client.clone();
        tokio::spawn(async move { client.accept_bi().await.expect("accept") })
    };
    let (slot, handle) = deferred_server_bidi(&lb).await;
    handle.mark_delivered();
    // A bidi stream is announced to the peer by its first bytes.
    handle.write_bytes(vec![1u8]).await.expect("write");
    let (mut peer_send, _peer_recv) =
        tokio::time::timeout(std::time::Duration::from_secs(5), accept)
            .await
            .expect("the peer sees the stream")
            .expect("accept task");
    handle.ensure_deferred_read_bridge().await.expect("bridge");
    peer_send.finish().await.expect("peer finish");
    // The bridge reads the end and gives the slot back on its own.
    slot_released(&slot).await;
    drop(handle);
    assert_eq!(abandoned(&slot), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_unfinished_send_stream_dropped_is_counted_as_abandoned() {
    let lb = loopback_pair().await;
    let b = send_budget(10_000, 1 << 20);
    for (finish, expected) in [(false, 1), (true, 0)] {
        let send = lb
            .server
            .open_uni()
            .await
            .expect("open")
            .await
            .expect("uni");
        let (slot, mut guard) = server_slot(false);
        let watch = guard.abandoned_watch();
        let (tx, error_slot) =
            spawn_uni_send_bridge_on(&RUNTIME, send, Some(guard), Some(b.clone()));
        let handle = ClientUniSendHandle::new_with_budget_and_slot(tx, Some(b.clone()), error_slot)
            .watching_slot(watch);
        handle.mark_delivered();
        if finish {
            handle.finish().expect("finish");
        }
        drop(handle);
        slot_released(&slot).await;
        assert_eq!(abandoned(&slot), expected, "finish={finish}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn reset_aborts_a_write_stalled_on_flow_control_and_settles_pending_writers() {
    let lb = loopback_pair().await;
    let b = send_budget(10_000, 16 << 20);
    let handle = open_uni_handle(&lb, &b).await;

    // Far above any default stream window and never read by the peer, so the
    // bridge parks inside write_all.
    handle
        .write_bytes(vec![7u8; 12 << 20])
        .await
        .expect("first write is admitted");
    let writer = {
        let handle = Arc::clone(&handle);
        tokio::spawn(async move {
            // Small writes queue behind the stalled one; the 257th parks on
            // the full command channel.
            loop {
                if let Err(e) = handle.write_bytes(vec![1u8; 512]).await {
                    return e.reason;
                }
            }
        })
    };
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    assert!(
        !writer.is_finished(),
        "the writer is parked behind the queue"
    );
    assert!(queued_send_bytes(&b).1 > 12 << 20, "bytes are still held");

    let mut peer = lb.server.accept_uni().await.expect("accept uni");
    handle.reset(7).expect("reset");

    let reason = tokio::time::timeout(std::time::Duration::from_secs(2), writer)
        .await
        .expect("a parked writer must settle after reset")
        .expect("join");
    assert!(reason.starts_with("E_STREAM_RESET"), "{reason}");
    wait_until("send reservations released", || {
        queued_send_bytes(&b) == (0, 0)
    })
    .await;
    let (_, outcome) = read_peer_to_end(&mut peer).await;
    assert_eq!(outcome, Err(StreamFault::PeerReset(7)));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn writes_then_finish_deliver_in_order_then_fin() {
    let lb = loopback_pair().await;
    let b = send_budget(5000, 1 << 20);
    let handle = open_uni_handle(&lb, &b).await;
    for part in [
        b"alpha-".as_slice(),
        b"beta-".as_slice(),
        b"gamma".as_slice(),
    ] {
        handle.write_bytes(part.to_vec()).await.expect("write");
    }
    handle.finish_wait_inner().await.expect("finish");
    let mut peer = lb.server.accept_uni().await.expect("accept uni");
    let (got, outcome) = read_peer_to_end(&mut peer).await;
    assert_eq!(got, b"alpha-beta-gamma");
    assert_eq!(outcome, Ok(()));
    wait_until("reservations released", || queued_send_bytes(&b) == (0, 0)).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn reset_after_a_completed_finish_is_a_no_op() {
    let lb = loopback_pair().await;
    let b = send_budget(5000, 1 << 20);
    let handle = open_uni_handle(&lb, &b).await;
    handle.write_bytes(b"done".to_vec()).await.expect("write");
    handle.finish_wait_inner().await.expect("finish");
    handle.reset(9).expect("late reset");
    let mut peer = lb.server.accept_uni().await.expect("accept uni");
    let (got, outcome) = read_peer_to_end(&mut peer).await;
    assert_eq!(got, b"done");
    assert_eq!(
        outcome,
        Ok(()),
        "a reset after FIN must not turn into RESET"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn the_abort_keeps_the_first_code_and_wakes_a_parked_future() {
    let abort = SendAbort::new();
    assert_eq!(abort.code(), None);
    // Fired before anyone waits: the signal is not lost.
    abort.fire(3);
    abort.fire(4);
    assert_eq!(abort.code(), Some(3));
    assert_eq!(abort.fired().await, 3);

    let late = Arc::new(SendAbort::new());
    let firer = Arc::clone(&late);
    tokio::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        firer.fire(9);
    });
    let parked = abortable(&late, std::future::pending::<()>());
    let outcome = tokio::time::timeout(std::time::Duration::from_secs(2), parked)
        .await
        .expect("a parked future must be aborted");
    assert_eq!(outcome, Err(9));
    assert_eq!(
        abortable(&late, async { 1 }).await,
        Err(9),
        "abort wins ties"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn enqueue_is_bounded_only_when_a_deadline_exists() {
    let (tx, mut rx) = mpsc::channel::<StreamCmd>(1);
    tx.try_send(StreamCmd::Finish).map_err(|_| ()).unwrap();
    let soon = Some(tokio::time::Instant::now() + std::time::Duration::from_millis(50));
    let err = enqueue_before(&tx, StreamCmd::Finish, soon)
        .await
        .expect_err("full queue");
    assert!(err.reason.starts_with("E_BACKPRESSURE_TIMEOUT"));
    rx.recv().await;
    enqueue_before(&tx, StreamCmd::Finish, None)
        .await
        .expect("room again");
    drop(rx);
    let err = enqueue_before(&tx, StreamCmd::Finish, None)
        .await
        .expect_err("bridge gone");
    assert!(err.reason.starts_with("E_STREAM_RESET"));
}
