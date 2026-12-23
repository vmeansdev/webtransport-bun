//! Unit tests for native stream handles, budgets, batching, and bridges.

use super::send_budget::SendChunk;
use super::*;
use crate::error::WtResult;
use crate::stream_fault::StreamFault;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use tokio::sync::{mpsc, oneshot};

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
        client_log: None,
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
    assert_eq!(data, vec![9u8; 400]);
    assert_eq!(b.session_metrics.queued_bytes.load(Ordering::Relaxed), 0);
    assert_eq!(
        b.server_metrics.queued_bytes_global.load(Ordering::Relaxed),
        0
    );
    assert_eq!(stream_queued.load(Ordering::Relaxed), 0);
}

// No budget configured → no reservation, no release, no panic.
#[test]
fn stream_chunk_without_budget_is_noop() {
    let mut chunk = StreamChunk::new(vec![1u8; 10], None, 0);
    assert!(chunk.detach_reservation().is_none());
    assert_eq!(chunk.take(), vec![1u8; 10]);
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
    assert_eq!(STREAM_BATCH_MAX_BYTES, 1 << 20);
    assert_eq!(resolve_batch_budget(u32::MAX, None), 1 << 20);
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
#[expect(
    unsafe_code,
    reason = "the test reads the MaybeUninit destination copy_to has filled"
)]
fn coalesced_chunks_concatenate_in_order_and_hold_reservations() {
    let stream_queued = Arc::new(AtomicU64::new(0));
    let b = budget(&stream_queued);
    assert!(b.try_reserve(3));
    assert!(b.try_reserve(2));
    let batch = CoalescedChunks::new(vec![
        StreamChunk::new(vec![1, 2, 3], Some(b.clone()), 3),
        StreamChunk::new(bytes::Bytes::from_static(&[4, 5]), Some(b.clone()), 2),
    ]);
    assert_eq!(batch.len, 5);
    assert_eq!(stream_queued.load(Ordering::Relaxed), 5);

    let mut dst = [std::mem::MaybeUninit::uninit(); 5];
    batch.copy_to(&mut dst);
    assert_eq!(
        // SAFETY: `copy_to` returns only once every byte has been written.
        dst.map(|byte| unsafe { byte.assume_init() }),
        [1, 2, 3, 4, 5]
    );
    assert_eq!(batch.to_contiguous(), vec![1, 2, 3, 4, 5]);
    // Still reserved: the bytes have not reached JavaScript yet.
    assert_eq!(stream_queued.load(Ordering::Relaxed), 5);

    drop(batch);
    assert_eq!(stream_queued.load(Ordering::Relaxed), 0);
    assert_eq!(b.session_metrics.queued_bytes.load(Ordering::Relaxed), 0);
}

#[test]
#[should_panic(expected = "payload shorter than its engine buffer")]
fn coalesced_chunks_refuse_to_leave_engine_memory_unwritten() {
    let batch = CoalescedChunks::for_tests(vec![1, 2, 3]);
    batch.copy_to(&mut [std::mem::MaybeUninit::uninit(); 4]);
}

// A preloaded bridge must not wait for another chunk or a timer.
#[tokio::test]
async fn bridge_batch_coalesces_queued_chunks_and_leaves_eof_behind() {
    for close_before_read in [false, true] {
        let (tx, read_rx) = mpsc::channel::<StreamChunk>(STREAM_CHANNEL_CAPACITY);
        let payload: Vec<_> = (0..300).map(|i| (i % 251) as u8).collect();
        for bytes in payload.chunks(100) {
            tx.try_send(StreamChunk::new(bytes.to_vec(), None, 0))
                .expect("fixture fits");
        }
        let mut sender = Some(tx);
        if close_before_read {
            sender.take();
        }
        let handle = UniRecvStream::new(read_rx, oneshot::channel::<u32>().0);
        let first = poll_once(handle.read_batch_inner(4096))
            .expect("ready bytes must not wait for more data")
            .expect("batch read")
            .expect("data");
        assert_eq!(first.len, 300);
        assert_eq!(
            first.to_contiguous(),
            payload,
            "coalesced bytes in source order"
        );
        drop(sender);
        assert!(
            poll_once(handle.read_batch_inner(4096))
                .expect("EOF ready")
                .expect("eof")
                .is_none()
        );
    }
}

// Whole chunks can cross the target. Each byte stays charged until the
// next read, regardless of whether its batch has already been dropped.
#[tokio::test]
async fn bridge_batch_stops_at_the_byte_budget() {
    let (tx, read_rx) = mpsc::channel::<StreamChunk>(STREAM_CHANNEL_CAPACITY);
    let b = budget(&Arc::new(AtomicU64::new(0)));
    let payload: Vec<_> = (0..400).map(|i| (i % 251) as u8).collect();
    for bytes in payload.chunks(100) {
        assert!(b.try_reserve(100));
        tx.try_send(StreamChunk::new(bytes.to_vec(), Some(b.clone()), 100))
            .expect("fixture fits");
    }
    let handle = UniRecvStream::new(read_rx, oneshot::channel::<u32>().0);
    *handle.budget.lock().unwrap() = BudgetSlot::Installed(b.clone());
    let charged = || {
        (
            b.stream_queued.load(Ordering::SeqCst),
            b.session_counter().load(Ordering::SeqCst),
            b.global_counter().load(Ordering::SeqCst),
        )
    };
    assert_eq!(charged(), (400, 400, 400));
    for (offset, outstanding) in [(0, 400), (200, 200)] {
        let batch = poll_once(handle.read_batch_inner(150))
            .expect("batch must not wait for more bytes")
            .expect("batch read")
            .expect("data");
        assert_eq!(
            batch.len, 200,
            "the chunk that crosses the budget completes"
        );
        assert_eq!(
            batch.to_contiguous(),
            &payload[offset..offset + 200],
            "batch starting at {offset}"
        );
        drop(batch);
        assert_eq!(
            handle.read_hold.held_bytes(),
            200,
            "hold all bytes until next read"
        );
        assert_eq!(
            charged(),
            (outstanding, outstanding, outstanding),
            "preserve all three tiers at {offset}"
        );
    }
    drop(tx);
    assert!(
        poll_once(handle.read_batch_inner(150))
            .expect("EOF ready")
            .expect("eof")
            .is_none()
    );
    assert_eq!(handle.read_hold.held_bytes(), 0);
    assert_eq!(charged(), (0, 0, 0), "EOF releases final batch");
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

/// A write larger than maxQueuedBytesPerStream used to park on a
/// reservation that could never succeed until E_BACKPRESSURE_TIMEOUT.
#[tokio::test(flavor = "current_thread")]
async fn a_write_larger_than_the_stream_budget_is_queued_in_order() {
    let (write_tx, mut write_rx) = mpsc::channel::<StreamCmd>(STREAM_CHANNEL_CAPACITY);
    let (_read_tx, read_rx) = mpsc::channel::<StreamChunk>(STREAM_CHANNEL_CAPACITY);
    let (stop_tx, _stop_rx) = oneshot::channel::<u32>();
    let handle = BidiStream::new(read_rx, write_tx, stop_tx);
    *handle.budget.lock().unwrap() = BudgetSlot::Deferred(deferred_config());
    let payload: Vec<u8> = (0..300_000u32).map(|i| (i % 251) as u8).collect();

    // Drain while admission progresses. Once the write returns, every
    // remaining piece must already be in the channel, including the tail.
    let mut got = Vec::new();
    let mut append = |cmd| {
        let StreamCmd::Data(chunk) = cmd else {
            panic!("unexpected control command")
        };
        let bytes = chunk.as_bytes();
        assert!((1..=1 << 16).contains(&bytes.len()), "invalid piece length");
        got.extend_from_slice(bytes);
        assert!(got.len() <= payload.len(), "write admitted extra bytes");
    };
    tokio::time::timeout(std::time::Duration::from_secs(3), async {
        let write = handle.write_bytes(payload.clone());
        tokio::pin!(write);
        loop {
            tokio::select! {
                biased;
                result = &mut write => {
                    result.expect("an oversized write must be queued, not timed out");
                    break;
                }
                cmd = write_rx.recv() => append(cmd.expect("write bridge closed early")),
            }
        }
        while let Ok(cmd) = write_rx.try_recv() {
            append(cmd);
        }
    })
    .await
    .expect("oversized admission must complete");
    assert_eq!(
        got.len(),
        payload.len(),
        "write returned without its full payload"
    );
    assert!(
        got == payload,
        "oversized write changed byte order or content"
    );
}

/// An accepted stream that is only ever written to (push-style server) must
/// still install its byte budget: the deferred config is otherwise dropped
/// on the floor and the documented queue limits go unenforced.
#[tokio::test(flavor = "current_thread")]
async fn write_path_materializes_deferred_budget() {
    let (write_tx, _write_rx) = mpsc::channel::<StreamCmd>(STREAM_CHANNEL_CAPACITY);
    let (_read_tx, read_rx) = mpsc::channel::<StreamChunk>(STREAM_CHANNEL_CAPACITY);
    let (stop_tx, _stop_rx) = oneshot::channel::<u32>();
    let handle = BidiStream::new(read_rx, write_tx, stop_tx);
    *handle.budget.lock().unwrap() = BudgetSlot::Deferred(deferred_config());

    handle
        .write_bytes(vec![7u8; 128])
        .await
        .expect("write must succeed");

    let installed = handle.budget.lock().unwrap().installed().cloned();
    let installed = installed.expect("write path must materialize the deferred budget");
    assert!(
        !matches!(*handle.budget.lock().unwrap(), BudgetSlot::Deferred(_)),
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
    let handle = BidiStream::new(read_rx, write_tx, stop_tx);
    *handle.budget.lock().unwrap() = BudgetSlot::Deferred(deferred_config());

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
        should_reset_on_oversized_chunk(b.max_stream + 1, Some(&b)),
        "chunks above max_stream must request stream reset"
    );
    assert!(
        !should_reset_on_oversized_chunk(b.max_stream, Some(&b)),
        "chunks at max_stream must be buffered"
    );
    assert!(
        !should_reset_on_oversized_chunk(b.max_stream + 1, None),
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
        client_log: None,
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
        tx.try_send(StreamCmd::Data(SendChunk::new(vec![0u8; 8], None)))
            .map_err(|_| ())
            .expect("fill the queue");
    }
    (tx, rx)
}

#[tokio::test]
async fn a_nonempty_write_cannot_enqueue_a_zero_byte_grant() {
    let budget = send_budget(30_000, 0);
    let (tx, rx) = mpsc::channel(1);
    let handle = UniSendStream::new_with_budget(tx, Some(budget.clone()));
    let result = poll_once(handle.write_bytes(vec![1])).expect("a zero grant fails at once");
    assert!(
        result
            .unwrap_err()
            .to_string()
            .starts_with("E_LIMIT_EXCEEDED")
    );
    assert!(rx.is_empty());
    assert_eq!(queued_send_bytes(&budget), (0, 0));
    handle.write_bytes(Vec::new()).await.expect("empty write");
}

#[tokio::test]
async fn an_abrupt_end_cancels_a_full_channel_write_without_draining_it() {
    for end in ["reset", "dispose", "peer", "session"] {
        let budget = send_budget(30_000, 1 << 20);
        let state = WriteState::new(BridgeRuntime::client_for_tests());
        let (tx, rx) = parked_bridge_queue();
        let handle =
            UniSendStream::new_with_budget_and_slot(tx, Some(budget.clone()), state.clone());
        let mut write = Box::pin(handle.write_bytes(vec![1; 16]));
        assert!(poll_once(write.as_mut()).is_none());
        assert_eq!(queued_send_bytes(&budget), (16, 16));
        let expected = match end {
            "reset" => {
                handle.reset(7);
                StreamFault::Code("E_STREAM_RESET")
            }
            "dispose" => {
                handle.dispose();
                StreamFault::Code("E_STREAM_RESET")
            }
            "peer" => {
                let fault = StreamFault::PeerStopped(9);
                state.record_fault(fault);
                fault
            }
            _ => {
                budget.session_metrics.lifecycle.close();
                StreamFault::Code("E_SESSION_CLOSED")
            }
        };
        let result = poll_once(write.as_mut()).expect("termination needs no capacity or timer");
        assert_eq!(
            result.unwrap_err().to_string(),
            expected.into_error().to_string()
        );
        assert_eq!(queued_send_bytes(&budget), (0, 0));
        assert_eq!(rx.len(), STREAM_CHANNEL_CAPACITY);
        assert_eq!(
            budget
                .session_metrics
                .stream_write_timeout_count
                .load(Ordering::Relaxed),
            0
        );
    }
}

#[test]
fn a_fin_waiting_for_a_channel_slot_runs_on_its_bridge_runtime() {
    use std::task::{Context, Wake, Waker};
    struct ReportWake(std::sync::mpsc::Sender<String>);
    impl Wake for ReportWake {
        fn wake(self: Arc<Self>) {
            let _ = self
                .0
                .send(std::thread::current().name().unwrap_or("").to_owned());
        }
    }

    for (runtime, name) in [
        (BridgeRuntime::server_for_tests(0), "wt-server"),
        (BridgeRuntime::client_for_tests(), "wt-client"),
    ] {
        let (tx, mut rx) = mpsc::channel(1);
        // Keep the channel full without sending an item, so only the FIN
        // wakes the registered receiver. Its waker runs on the sending task.
        let permit = tx.try_reserve().unwrap();
        let (woke, received) = std::sync::mpsc::channel();
        let waker = Waker::from(Arc::new(ReportWake(woke)));
        assert!(rx.poll_recv(&mut Context::from_waker(&waker)).is_pending());
        WriteState::new(runtime).send_finish(&tx);
        drop(permit);
        assert_eq!(
            received
                .recv_timeout(std::time::Duration::from_secs(2))
                .unwrap(),
            name
        );
        assert!(matches!(rx.try_recv(), Ok(StreamCmd::Finish)));
    }
}

#[tokio::test(start_paused = true)]
async fn a_write_behind_a_full_command_queue_fails_at_the_deadline_and_releases_its_bytes() {
    let b = send_budget(200, 1 << 20);
    let (tx, _rx) = parked_bridge_queue();
    let handle = UniSendStream::new_with_budget(tx, Some(b.clone()));

    let started = tokio::time::Instant::now();
    let outcome = tokio::time::timeout(
        std::time::Duration::from_millis(1500),
        handle.write_bytes(vec![1u8; 512]),
    )
    .await
    .expect("the write must fail at its deadline, not pend until the session ends");
    assert_eq!(started.elapsed(), std::time::Duration::from_millis(200));
    assert!(
        outcome
            .expect_err("queue is full")
            .to_string()
            .starts_with("E_BACKPRESSURE_TIMEOUT"),
    );
    assert_eq!(queued_send_bytes(&b), (0, 0), "the reservation is released");
}

#[tokio::test(start_paused = true)]
async fn a_bidi_write_behind_a_full_command_queue_fails_at_the_deadline() {
    let (tx, _rx) = parked_bridge_queue();
    let (_read_tx, read_rx) = mpsc::channel::<StreamChunk>(STREAM_CHANNEL_CAPACITY);
    let (stop_tx, _stop_rx) = oneshot::channel::<u32>();
    let handle = BidiStream::new(read_rx, tx, stop_tx);
    *handle.budget.lock().unwrap() = BudgetSlot::Deferred(DeferredStreamBudgetConfig::new(
        Arc::new(crate::server_metrics::ServerMetrics::default()),
        Arc::new(crate::session_registry::SessionMetrics::default()),
        1 << 30,
        1 << 30,
        1 << 20,
        200,
    ));

    let started = tokio::time::Instant::now();
    let outcome = tokio::time::timeout(
        std::time::Duration::from_millis(1500),
        handle.write_bytes(vec![1u8; 512]),
    )
    .await
    .expect("the write must fail at its deadline, not pend");
    assert_eq!(started.elapsed(), std::time::Duration::from_millis(200));
    assert!(
        outcome
            .expect_err("queue is full")
            .to_string()
            .starts_with("E_BACKPRESSURE_TIMEOUT"),
    );
    let send = handle.send_budget.lock().unwrap().clone().expect("budget");
    assert_eq!(queued_send_bytes(&send), (0, 0));
    assert_eq!(send.stream_queued.load(Ordering::Relaxed), 0);
}

#[tokio::test(start_paused = true)]
async fn finish_wait_behind_a_full_command_queue_fails_at_the_deadline() {
    let b = send_budget(200, 1 << 20);
    let (tx, _rx) = parked_bridge_queue();
    let handle = UniSendStream::new_with_budget(tx, Some(b));

    let started = tokio::time::Instant::now();
    let outcome = tokio::time::timeout(
        std::time::Duration::from_millis(1500),
        handle.finish_wait_inner(),
    )
    .await
    .expect("finishWait must be bounded");
    assert_eq!(started.elapsed(), std::time::Duration::from_millis(200));
    assert!(
        outcome
            .expect_err("queue is full")
            .to_string()
            .starts_with("E_BACKPRESSURE_TIMEOUT"),
    );
    // The stream stays resettable: reset is out of band and never queues.
    handle.reset(5);
}

pub(super) struct Loopback {
    pub(super) client: wtransport::Connection,
    pub(super) server: wtransport::Connection,
    _client_endpoint: wtransport::Endpoint<wtransport::endpoint::endpoint_side::Client>,
    _server_endpoint: wtransport::Endpoint<wtransport::endpoint::endpoint_side::Server>,
}

async fn loopback_pair() -> Loopback {
    loopback_pair_with(None).await
}

/// A loopback pair whose server advertises `server_transport` (QUIC
/// defaults when `None`).
pub(super) async fn loopback_pair_with(
    server_transport: Option<wtransport::config::QuicTransportConfig>,
) -> Loopback {
    use wtransport::{ClientConfig, Endpoint, Identity, ServerConfig};
    let identity = Identity::self_signed(["localhost", "127.0.0.1"]).expect("identity");
    let builder = ServerConfig::builder().with_bind_address(([127, 0, 0, 1], 0).into());
    let config = match server_transport {
        Some(transport) => builder.with_custom_transport(identity, transport).build(),
        None => builder.with_identity(identity).build(),
    };
    let server_endpoint = Endpoint::server(config).expect("server endpoint");
    let port = server_endpoint.local_addr().expect("addr").port();
    let accept = tokio::spawn(async move {
        let request = server_endpoint.accept().await.await.expect("incoming");
        let session = request.accept().await.expect("session");
        (server_endpoint, session)
    });
    let client_endpoint = Endpoint::client(
        ClientConfig::builder()
            // The peer is IPv4 loopback. Keep both endpoints on that
            // interface and avoid platform-specific dual-stack routing.
            .with_bind_address(([127, 0, 0, 1], 0).into())
            .with_no_cert_validation()
            .build(),
    )
    .expect("client endpoint");
    // Bound the entire handshake, including the server half. Surface an
    // accept task failure immediately instead of timing out on the client.
    let (client, (server_endpoint, server)) =
        tokio::time::timeout(std::time::Duration::from_secs(10), async {
            tokio::join!(
                client_endpoint.connect(format!("https://127.0.0.1:{port}")),
                async { accept.await.expect("accept task") }
            )
        })
        .await
        .expect("both loopback endpoints connect in time");
    let client = client.expect("connect");
    Loopback {
        client,
        server,
        _client_endpoint: client_endpoint,
        _server_endpoint: server_endpoint,
    }
}

fn credit_limited_transport(bidi: u32, uni: u32) -> wtransport::config::QuicTransportConfig {
    let mut transport = wtransport::config::QuicTransportConfig::default();
    transport.max_concurrent_bidi_streams(bidi.into());
    transport.max_concurrent_uni_streams(uni.into());
    transport
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_open_without_peer_bidi_credit_is_refused_at_once_and_succeeds_once_credit_returns() {
    // The session's CONNECT request takes one of the two.
    let lb = loopback_pair_with(Some(credit_limited_transport(2, 8))).await;
    let opening = open_with_credit(lb.client.open_bi()).expect("first stream has credit");
    let (mut send, _recv) = opening.await.expect("bi");
    assert_eq!(
        open_with_credit(lb.client.open_bi())
            .err()
            .map(|refusal| refusal.to_string())
            .as_deref(),
        Some("E_LIMIT_EXCEEDED: no stream credit from the peer"),
    );

    send.finish().await.expect("finish");
    let (mut peer_send, mut peer_recv) =
        tokio::time::timeout(std::time::Duration::from_secs(5), lb.server.accept_bi())
            .await
            .expect("accept in time")
            .expect("accept");
    let mut buf = [0u8; 16];
    while tokio::time::timeout(std::time::Duration::from_secs(5), peer_recv.read(&mut buf))
        .await
        .expect("read in time")
        .expect("read")
        .is_some()
    {}
    peer_send.finish().await.expect("peer finish");

    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        match open_with_credit(lb.client.open_bi()) {
            Ok(_) => break,
            Err(refusal) => {
                assert_eq!(
                    refusal.to_string(),
                    "E_LIMIT_EXCEEDED: no stream credit from the peer"
                );
                assert!(
                    tokio::time::Instant::now() < deadline,
                    "credit never returned"
                );
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_open_without_peer_uni_credit_is_refused_at_once() {
    // HTTP/3 takes some of the peer's uni credit for its own streams.
    let lb = loopback_pair_with(Some(credit_limited_transport(8, 6))).await;
    let mut held = Vec::new();
    let refusal = loop {
        match open_with_credit(lb.client.open_uni()) {
            Ok(opening) => held.push(opening.await.expect("uni")),
            Err(refusal) => break refusal.to_string(),
        }
        assert!(held.len() <= 6, "more uni streams than the peer's credit");
    };
    assert_eq!(refusal, "E_LIMIT_EXCEEDED: no stream credit from the peer");
    assert!(!held.is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_open_on_a_closed_connection_reports_the_session_end() {
    let lb = loopback_pair().await;
    lb.client.close(0u32.into(), b"");
    let message = open_with_credit(lb.client.open_bi())
        .err()
        .expect("refused")
        .to_string();
    assert!(message.starts_with("E_SESSION_CLOSED"), "{message}");
}

async fn open_uni_handle(lb: &Loopback, budget: &StreamBudget) -> Arc<UniSendStream> {
    let send = lb
        .client
        .open_uni()
        .await
        .expect("open")
        .await
        .expect("uni");
    let (tx, slot) = spawn_uni_send_bridge_on(
        BridgeRuntime::server_for_tests(0),
        send,
        None,
        Some(budget.clone()),
    );
    Arc::new(UniSendStream::new_with_budget_and_slot(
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
            match bridges_read::read_wire(recv, &mut buf).await {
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

pub(super) type ServerSlot = (
    Arc<crate::server_metrics::ServerMetrics>,
    Arc<crate::session_registry::SessionMetrics>,
    std::sync::Mutex<Option<tokio::sync::futures::OwnedNotified>>,
);

pub(super) fn server_slot(bidi: bool) -> (ServerSlot, StreamGuard) {
    let metrics = Arc::new(crate::server_metrics::ServerMetrics::default());
    let session = Arc::new(crate::session_registry::SessionMetrics::default());
    let counter = if bidi {
        &session.streams_bidi_active
    } else {
        &session.streams_uni_active
    };
    assert!(metrics.try_admit_stream_with_session(counter, 8, 8));
    // Subscribe before handing off the guard so even synchronous release is observed.
    let notify = Arc::new(tokio::sync::Notify::new());
    let released = std::sync::Mutex::new(Some(notify.clone().notified_owned()));
    let guard = StreamGuard::server(
        Arc::clone(&metrics),
        Arc::clone(&session),
        if bidi {
            crate::client_stream::StreamKind::Bidi
        } else {
            crate::client_stream::StreamKind::Uni
        },
        Some(notify),
    );
    ((metrics, session, released), guard)
}

async fn deferred_server_bidi(lb: &Loopback) -> (ServerSlot, BidiStream) {
    let (send, recv) = lb
        .server
        .open_bi()
        .await
        .expect("open")
        .await
        .expect("bidi");
    let (slot, guard) = server_slot(true);
    let handle =
        BidiStream::new_deferred(recv, send, guard, None, BridgeRuntime::server_for_tests(0));
    (slot, handle)
}

fn abandoned(slot: &ServerSlot) -> u64 {
    slot.0.streams_abandoned.load(Ordering::Relaxed)
}

async fn slot_released(slot: &ServerSlot) {
    // SlotRelease updates server, session and abandonment counters separately
    // before notifying waiters. The first decrement alone is not a barrier.
    let released = slot.2.lock().unwrap().take().expect("one release per slot");
    tokio::time::timeout(std::time::Duration::from_secs(3), released)
        .await
        .expect("the stream slot is released");
    assert_eq!(slot.0.streams_active.load(Ordering::Relaxed), 0);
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
        assert!(metrics.try_admit_stream(crate::client_stream::StreamKind::Bidi, 1));
        let mut guard =
            StreamGuard::client(Arc::clone(&metrics), crate::client_stream::StreamKind::Bidi);
        if abandon {
            guard.mark_abandoned();
        }
        drop(guard);
        assert_eq!(metrics.streams_active.load(Ordering::Relaxed), 0);
        assert_eq!(metrics.streams_abandoned.load(Ordering::Relaxed), expected);
    }
}

#[test]
fn a_client_session_warns_on_its_first_abandoned_stream_only() {
    let (tx, mut rx) = tokio::sync::mpsc::channel(8);
    let chan = crate::client_log::ClientLogChannel::for_tests(tx, false);
    let metrics = Arc::new(crate::client::ClientMetrics {
        log: Some(chan.for_session("client-1", "127.0.0.1", 4433)),
        ..Default::default()
    });
    for _ in 0..3 {
        assert!(metrics.try_admit_stream(crate::client_stream::StreamKind::Uni, 1));
        let mut guard =
            StreamGuard::client(Arc::clone(&metrics), crate::client_stream::StreamKind::Uni);
        guard.mark_abandoned();
        drop(guard);
    }
    assert_eq!(metrics.streams_abandoned.load(Ordering::Relaxed), 3);
    let event = rx.try_recv().expect("one warning");
    assert_eq!(
        (event.level.as_str(), event.msg.as_str()),
        ("warn", crate::server_metrics::ABANDONED_STREAM_WARNING)
    );
    assert!(rx.try_recv().is_err(), "warned once");
}

#[tokio::test(start_paused = true)]
async fn repeated_send_budget_timeouts_share_a_single_log_event() {
    let (tx, mut rx) = tokio::sync::mpsc::channel(8);
    let chan = crate::client_log::ClientLogChannel::for_tests(tx, false);
    let budget = StreamBudget {
        client_log: Some(chan.for_session("client-1", "127.0.0.1", 4433)),
        ..send_budget(100, 4)
    }
    .for_send();
    assert!(budget.try_reserve(4));
    for _ in 0..3 {
        assert!(
            !tokio::time::timeout(std::time::Duration::from_secs(1), budget.reserve_or_wait(4))
                .await
                .expect("bounded budget wait")
        );
    }
    let event = rx.try_recv().expect("one event");
    assert_eq!(
        event.msg,
        "backpressure timeout: stream write (E_BACKPRESSURE_TIMEOUT)"
    );
    assert!(rx.try_recv().is_err());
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
    handle.dispose();
    slot_released(&slot).await;
    drop(handle);
    assert_eq!(abandoned(&slot), 0, "disposed");

    let (slot, handle) = deferred_server_bidi(&lb).await;
    handle.mark_delivered();
    handle.stop_sending(3).expect("stopSending");
    handle.reset(3).expect("reset");
    slot_released(&slot).await;
    drop(handle);
    assert_eq!(abandoned(&slot), 0, "stopped and reset");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_bidi_stream_with_one_half_open_holds_its_slot_and_counts_it_if_dropped() {
    let lb = loopback_pair().await;

    let (slot, handle) = deferred_server_bidi(&lb).await;
    handle.mark_delivered();
    handle.stop_sending(3).expect("stopSending");
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    assert_eq!(
        slot.0.streams_active.load(Ordering::Relaxed),
        1,
        "send open"
    );
    drop(handle);
    slot_released(&slot).await;
    assert_eq!(abandoned(&slot), 1, "writable never ended");

    let (slot, handle) = deferred_server_bidi(&lb).await;
    handle.mark_delivered();
    handle.reset(4).expect("reset");
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    assert_eq!(
        slot.0.streams_active.load(Ordering::Relaxed),
        1,
        "recv open"
    );
    drop(handle);
    slot_released(&slot).await;
    assert_eq!(abandoned(&slot), 1, "readable never ended");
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
    let handle = BidiStream::new_deferred_with_budget(
        recv,
        send,
        guard,
        send_budget(10_000, 1 << 20),
        BridgeRuntime::server_for_tests(0),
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
    let (tx, error_slot) = spawn_uni_send_bridge_on(
        BridgeRuntime::server_for_tests(0),
        send,
        Some(guard),
        Some(b.clone()),
    );
    let handle =
        UniSendStream::new_with_budget_and_slot(tx, Some(b), error_slot).watching_slot(watch);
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
    handle.finish_wait_inner().await.expect("finish");
    // The bridge reads the end and gives the slot back on its own.
    slot_released(&slot).await;
    drop(handle);
    assert_eq!(abandoned(&slot), 0);
}

/// A server bidi stream the client opened and announced with one byte,
/// as a deferred handle holding a server slot, and the client's halves.
async fn accepted_server_bidi(
    lb: &Loopback,
) -> (
    ServerSlot,
    BidiStream,
    wtransport::SendStream,
    wtransport::RecvStream,
) {
    let (mut peer_send, peer_recv) = lb
        .client
        .open_bi()
        .await
        .expect("open")
        .await
        .expect("bidi");
    peer_send.write_all(&[1]).await.expect("announce");
    let (send, recv) =
        tokio::time::timeout(std::time::Duration::from_secs(5), lb.server.accept_bi())
            .await
            .expect("the server sees the stream")
            .expect("accept");
    let (slot, guard) = server_slot(true);
    let handle =
        BidiStream::new_deferred(recv, send, guard, None, BridgeRuntime::server_for_tests(0));
    handle.mark_delivered();
    let first = handle
        .read_inner()
        .await
        .expect("first read")
        .expect("data");
    assert_eq!(first.as_ref(), &[1]);
    (slot, handle, peer_send, peer_recv)
}

fn active(slot: &ServerSlot) -> u64 {
    slot.0.streams_active.load(Ordering::Relaxed)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn reset_ends_only_the_send_half_and_sends_no_stop_sending() {
    let lb = loopback_pair().await;
    let (slot, handle, mut peer_send, mut peer_recv) = accepted_server_bidi(&lb).await;
    handle.reset(5).expect("reset");
    let (_, peer_read) = read_peer_to_end(&mut peer_recv).await;
    assert_eq!(peer_read, Err(StreamFault::PeerReset(5)));
    // No STOP_SENDING reached the peer: its writes still go through.
    assert!(
        tokio::time::timeout(std::time::Duration::from_millis(300), peer_send.stopped())
            .await
            .is_err(),
        "the peer was stopped"
    );
    peer_send.write_all(&[2]).await.expect("peer write");
    let next = handle.read_inner().await.expect("read").expect("data");
    assert_eq!(next.as_ref(), &[2]);
    assert_eq!(active(&slot), 1, "the receive half is still open");
    peer_send.finish().await.expect("peer finish");
    assert!(handle.read_inner().await.expect("eof").is_none());
    slot_released(&slot).await;
    drop(handle);
    assert_eq!(abandoned(&slot), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_peer_reset_leaves_the_send_half_open_and_the_slot_held() {
    let lb = loopback_pair().await;
    let (slot, handle, mut peer_send, mut peer_recv) = accepted_server_bidi(&lb).await;
    peer_send.reset(42).expect("peer reset");
    let err = handle
        .read_inner()
        .await
        .expect_err("the read sees the reset");
    assert_eq!(err.to_string(), StreamFault::PeerReset(42).message());
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    assert_eq!(active(&slot), 1, "the send half is still open");
    handle
        .write_bytes(vec![7])
        .await
        .expect("write after the peer reset");
    handle.finish_wait_inner().await.expect("finish");
    let (got, peer_read) = read_peer_to_end(&mut peer_recv).await;
    assert_eq!((got, peer_read), (vec![7], Ok(())));
    slot_released(&slot).await;
    drop(handle);
    assert_eq!(abandoned(&slot), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_idle_send_half_ends_on_the_peers_stop_sending_once_its_receive_half_ended() {
    let lb = loopback_pair().await;
    let (slot, handle, mut peer_send, mut peer_recv) = accepted_server_bidi(&lb).await;
    // What a destroyed peer stream sends: STOP_SENDING and RESET_STREAM.
    peer_recv
        .quic_stream_mut()
        .stop(43u32.into())
        .expect("peer stop");
    peer_send.reset(42).expect("peer reset");
    handle
        .read_inner()
        .await
        .expect_err("the read sees the reset");
    // No write ever touches the send half, yet the slot comes back.
    slot_released(&slot).await;
    let err = handle
        .write_bytes(vec![1])
        .await
        .expect_err("the half is over");
    assert_eq!(err.to_string(), StreamFault::PeerStopped(43).message());
    drop(handle);
    assert_eq!(abandoned(&slot), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_local_stop_lets_an_idle_send_half_end_on_the_peers_stop_sending() {
    let lb = loopback_pair().await;
    for peer_stops_first in [true, false] {
        let (slot, handle, _peer_send, peer_recv) = accepted_server_bidi(&lb).await;
        if peer_stops_first {
            peer_recv.stop(10);
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            assert_eq!(active(&slot), 1, "the receive half is still open");
            handle.stop_sending(8).expect("stop");
        } else {
            handle.stop_sending(8).expect("stop");
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
            assert_eq!(active(&slot), 1, "the send half is still open");
            peer_recv.stop(10);
        }
        slot_released(&slot).await;
        let err = handle
            .write_bytes(vec![1])
            .await
            .expect_err("the half is over");
        assert_eq!(
            err.to_string(),
            StreamFault::PeerStopped(10).message(),
            "peer_stops_first={peer_stops_first}"
        );
        drop(handle);
        assert_eq!(abandoned(&slot), 0);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_idle_send_watch_starts_once_and_ends_on_a_write_or_dispose() {
    let lb = loopback_pair().await;
    let watchers = |handle: &BidiStream| Arc::strong_count(&handle.lazy_send_stream) - 1;

    let (_slot, handle, _peer_send, mut peer_recv) = accepted_server_bidi(&lb).await;
    assert_eq!(watchers(&handle), 0, "a lazy send half is not watched");
    handle.stop_sending(8).expect("stop");
    handle.watch_idle_send_half();
    assert_eq!(watchers(&handle), 1);
    handle.write_bytes(vec![3]).await.expect("write");
    wait_until("a write ends the watch", || watchers(&handle) == 0).await;
    handle.finish_wait_inner().await.expect("finish");
    let (got, outcome) = read_peer_to_end(&mut peer_recv).await;
    assert_eq!((got, outcome), (vec![3], Ok(())));

    let (slot, handle, _peer_send, _peer_recv) = accepted_server_bidi(&lb).await;
    handle.stop_sending(8).expect("stop");
    assert_eq!(watchers(&handle), 1);
    handle.dispose();
    wait_until("dispose ends the watch", || watchers(&handle) == 0).await;
    slot_released(&slot).await;

    let (slot, handle, _peer_send, _peer_recv) = accepted_server_bidi(&lb).await;
    handle.stop_sending(8).expect("stop");
    handle.reset(4).expect("reset");
    wait_until("a reset ends the watch", || watchers(&handle) == 0).await;
    slot_released(&slot).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_read_that_finds_the_session_gone_starts_no_watch() {
    let lb = loopback_pair().await;
    let (_slot, handle, _peer_send, _peer_recv) = accepted_server_bidi(&lb).await;
    lb.server.close(0u32.into(), b"bye");
    let err = handle.read_inner().await.expect_err("session gone");
    assert!(
        err.to_string().starts_with("E_SESSION_CLOSED"),
        "{}",
        err.to_string()
    );
    assert_eq!(Arc::strong_count(&handle.lazy_send_stream), 1);
}

#[test]
fn only_a_read_that_ends_the_stream_itself_starts_a_watch() {
    let data: WtResult<Option<u8>> = Ok(Some(1));
    let eof: WtResult<Option<u8>> = Ok(None);
    let reset: WtResult<Option<u8>> = Err(StreamFault::PeerReset(3).into_error());
    let gone: WtResult<Option<u8>> = Err(StreamFault::Code("E_SESSION_CLOSED").into_error());
    assert!(!read_ended_receive_half(&data));
    assert!(read_ended_receive_half(&eof));
    assert!(read_ended_receive_half(&reset));
    assert!(!read_ended_receive_half(&gone));
}

/// What an idle send half costs while it waits for the peer, before (a
/// write bridge with its 256-slot command queue) and after (the watcher).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_idle_send_watch_costs_less_than_a_write_bridge() {
    let lb = loopback_pair().await;
    let (send, _recv) = lb
        .client
        .open_bi()
        .await
        .expect("open")
        .await
        .expect("bidi");
    let (_tx, rx) = mpsc::channel::<StreamCmd>(STREAM_CHANNEL_CAPACITY);
    let bridge = run_write_bridge(
        send,
        rx,
        WriteState::new(BridgeRuntime::server_for_tests(0)),
    );
    // tokio allocates the first 32-slot block of a bounded channel up front.
    let queue_block = 32 * std::mem::size_of::<StreamCmd>();
    let before = std::mem::size_of_val(&bridge) + queue_block;
    drop(bridge);

    let (send, _recv) = lb
        .client
        .open_bi()
        .await
        .expect("open")
        .await
        .expect("bidi");
    let stopped = send.quic_stream().stopped();
    let (_cancel_tx, cancel_rx) = oneshot::channel();
    let watch = watch_lazy_send_stop(
        stopped,
        cancel_rx,
        Arc::new(std::sync::Mutex::new(Some(send))),
        Arc::new(std::sync::Mutex::new(None)),
        WriteState::new(BridgeRuntime::server_for_tests(0)),
    );
    let after = std::mem::size_of_val(&watch);
    eprintln!(
        "idle send half: write bridge {before} bytes (future + queue block), watcher {after} bytes"
    );
    assert!(after < before, "watcher {after} >= bridge {before}");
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
        let (tx, error_slot) = spawn_uni_send_bridge_on(
            BridgeRuntime::server_for_tests(0),
            send,
            Some(guard),
            Some(b.clone()),
        );
        let handle = UniSendStream::new_with_budget_and_slot(tx, Some(b.clone()), error_slot)
            .watching_slot(watch);
        handle.mark_delivered();
        if finish {
            handle.finish();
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
    // bridge parks inside the chunk's write.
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
                    return e.to_string();
                }
            }
        })
    };
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    assert!(
        !writer.is_finished(),
        "the writer is parked behind the queue"
    );
    // All but what QUIC took into the peer's stream window (1.25 MB by
    // default), which the bridge has given back.
    assert!(queued_send_bytes(&b).1 > 10 << 20, "bytes are still held");

    let mut peer = lb.server.accept_uni().await.expect("accept uni");
    handle.reset(7);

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
    handle.reset(9);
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
    let err = enqueue_before(&tx, StreamCmd::Finish, soon, None, None)
        .await
        .expect_err("full queue");
    assert!(err.to_string().starts_with("E_BACKPRESSURE_TIMEOUT"));
    rx.recv().await;
    enqueue_before(&tx, StreamCmd::Finish, None, None, None)
        .await
        .expect("room again");
    drop(rx);
    let err = enqueue_before(&tx, StreamCmd::Finish, None, None, None)
        .await
        .expect_err("bridge gone");
    assert!(err.to_string().starts_with("E_STREAM_RESET"));
}

/// A write that passed the fault check while the bridge was recording the
/// peer's STOP_SENDING finds the queue closed: it must report that stop,
/// with its code, not a codeless reset.
#[tokio::test(flavor = "current_thread")]
async fn a_closed_queue_reports_the_fault_that_ended_the_half() {
    let (tx, rx) = mpsc::channel::<StreamCmd>(1);
    drop(rx);
    let state = WriteState::new(BridgeRuntime::server_for_tests(0));
    state.record_fault(StreamFault::PeerStopped(41));
    let err = enqueue_before(&tx, StreamCmd::Finish, None, Some(&state), None)
        .await
        .expect_err("bridge gone");
    assert_eq!(
        err.to_string(),
        "E_STOP_SENDING: stream stopped by peer (code 41)"
    );
}

/// A half the session's end cut off stays E_SESSION_CLOSED when a teardown
/// reset marks it finished afterwards; a plain local reset or finish, with no
/// fault behind it, is still E_STREAM_RESET.
#[test]
fn an_ended_half_reports_its_fault_over_a_later_reset() {
    let state = WriteState::new(BridgeRuntime::server_for_tests(0));
    assert_eq!(ended_half_error(Some(&state)).to_string(), "E_STREAM_RESET");
    assert_eq!(ended_half_error(None).to_string(), "E_STREAM_RESET");
    state.record_fault(StreamFault::Code("E_SESSION_CLOSED"));
    assert_eq!(
        ended_half_error(Some(&state)).to_string(),
        "E_SESSION_CLOSED"
    );
}

// The chunk a JavaScript readable reads ahead of its reader waits in the
// readable's queue: the reservation of a handle's last read stays charged to
// all three tiers until its next read begins, and the next read keeps its own.
#[tokio::test(flavor = "current_thread")]
async fn a_read_keeps_its_reservation_until_the_next_read() {
    let stream_queued = Arc::new(AtomicU64::new(0));
    let b = budget(&stream_queued);
    let (tx, read_rx) = mpsc::channel::<StreamChunk>(STREAM_CHANNEL_CAPACITY);
    for len in [300usize, 200] {
        assert!(b.try_reserve(len as u64));
        tx.send(StreamChunk::new(
            vec![1u8; len],
            Some(b.clone()),
            len as u64,
        ))
        .await
        .unwrap();
    }
    drop(tx);
    let handle = UniRecvStream::new(read_rx, oneshot::channel::<u32>().0);
    let session = || b.session_metrics.queued_bytes.load(Ordering::Relaxed);
    let global = || b.server_metrics.queued_bytes_global.load(Ordering::Relaxed);

    let first = handle.read_inner().await.expect("read").expect("data");
    assert_eq!(first.as_ref().len(), 300);
    assert_eq!(handle.read_hold.held_bytes(), 300);
    assert_eq!(
        (stream_queued.load(Ordering::Relaxed), session(), global()),
        (500, 500, 500)
    );

    let second = handle.read_inner().await.expect("read").expect("data");
    assert_eq!(second.as_ref().len(), 200);
    assert_eq!(handle.read_hold.held_bytes(), 200);
    assert_eq!(
        (stream_queued.load(Ordering::Relaxed), session(), global()),
        (200, 200, 200)
    );

    assert!(handle.read_inner().await.expect("eof").is_none());
    assert_eq!(handle.read_hold.held_bytes(), 0);
    assert_eq!(
        (stream_queued.load(Ordering::Relaxed), session(), global()),
        (0, 0, 0)
    );
}

// A batch keeps the reservations of all its chunks, as one, past the crossing.
#[tokio::test(flavor = "current_thread")]
async fn a_batch_read_keeps_every_chunk_reservation_until_the_next_read() {
    let stream_queued = Arc::new(AtomicU64::new(0));
    let b = budget(&stream_queued);
    let (tx, read_rx) = mpsc::channel::<StreamChunk>(STREAM_CHANNEL_CAPACITY);
    for _ in 0..3 {
        assert!(b.try_reserve(100));
        tx.send(StreamChunk::new(vec![2u8; 100], Some(b.clone()), 100))
            .await
            .unwrap();
    }
    let handle = UniRecvStream::new(read_rx, oneshot::channel::<u32>().0);

    let batch = handle
        .read_batch_inner(250)
        .await
        .expect("batch")
        .expect("data");
    assert_eq!(batch.len, 300);
    drop(batch);
    assert_eq!(handle.read_hold.held_bytes(), 300);
    assert_eq!(stream_queued.load(Ordering::Relaxed), 300);
    drop(tx);
    assert!(handle.read_batch_inner(250).await.expect("eof").is_none());
    assert_eq!(stream_queued.load(Ordering::Relaxed), 0);
    assert_eq!(b.session_metrics.queued_bytes.load(Ordering::Relaxed), 0);
}

// STOP_SENDING and dispose end the readable: what its last read kept goes.
#[tokio::test(flavor = "current_thread")]
async fn stop_sending_and_dispose_release_the_kept_reservation() {
    let stream_queued = Arc::new(AtomicU64::new(0));
    let b = budget(&stream_queued);
    let read_once = |n: usize| {
        let (tx, read_rx) = mpsc::channel::<StreamChunk>(STREAM_CHANNEL_CAPACITY);
        assert!(b.try_reserve(n as u64));
        tx.try_send(StreamChunk::new(vec![3u8; n], Some(b.clone()), n as u64))
            .unwrap();
        (tx, read_rx)
    };

    let (_tx, rx) = read_once(40);
    let (stop_tx, _stop_rx) = oneshot::channel::<u32>();
    let uni = UniRecvStream::new(rx, stop_tx);
    uni.read_inner().await.expect("read").expect("data");
    assert_eq!(stream_queued.load(Ordering::Relaxed), 40);
    uni.stop_sending(7).expect("stop");
    assert_eq!(stream_queued.load(Ordering::Relaxed), 0);

    let (_tx, rx) = read_once(50);
    let uni = UniRecvStream::new(rx, oneshot::channel::<u32>().0);
    uni.read_inner().await.expect("read").expect("data");
    uni.dispose_resources();
    assert_eq!(stream_queued.load(Ordering::Relaxed), 0);

    for stop in [true, false] {
        let (_tx, rx) = read_once(60);
        let (write_tx, _write_rx) = mpsc::channel::<StreamCmd>(1);
        let (stop_tx, _stop_rx) = oneshot::channel::<u32>();
        let bidi = BidiStream::new(rx, write_tx, stop_tx);
        bidi.read_inner().await.expect("read").expect("data");
        assert_eq!(bidi.read_hold.held_bytes(), 60);
        if stop {
            bidi.stop_sending(7).expect("stop");
        } else {
            bidi.dispose_resources();
        }
        assert_eq!(stream_queued.load(Ordering::Relaxed), 0);
    }
    assert_eq!(b.session_metrics.queued_bytes.load(Ordering::Relaxed), 0);
}

/// How a handle lets go of its send half in the abandoned-send tests.
#[derive(Clone, Copy, Debug)]
enum LetGo {
    /// The finaliser: the application dropped the stream.
    Drop,
    /// Deterministic teardown with no finish before it.
    Dispose,
}

fn let_go<T: Disposable>(handle: T, how: LetGo) {
    if let LetGo::Dispose = how {
        handle.dispose_stream();
    }
    drop(handle);
}

trait Disposable {
    fn dispose_stream(&self);
}

impl Disposable for Arc<UniSendStream> {
    fn dispose_stream(&self) {
        self.dispose();
    }
}

impl Disposable for BidiStream {
    fn dispose_stream(&self) {
        self.dispose();
    }
}

async fn read_peer_exactly(recv: &mut wtransport::RecvStream, n: usize) {
    let mut buf = vec![0u8; n];
    tokio::time::timeout(std::time::Duration::from_secs(5), recv.read_exact(&mut buf))
        .await
        .expect("the peer reads the bytes within 5s")
        .expect("read");
}

fn resets_sent(conn: &wtransport::Connection) -> u64 {
    conn.quic_connection().stats().frame_tx.reset_stream
}

/// STREAM frames sent, a FIN alone included.
fn stream_frames_sent(conn: &wtransport::Connection) -> u64 {
    conn.quic_connection().stats().frame_tx.stream
}

/// More than the peer takes in one read, all of it written (the writes
/// resolved) before the handle lets go and before the peer reads any of it.
fn unread_payload() -> Vec<u8> {
    (0..256 * 1024).map(|i| (i % 251) as u8).collect()
}

/// The peer reads every byte of the resolved writes, then a clean end: the
/// half is finished, not reset, which would discard the bytes the peer has
/// not read yet.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_uni_send_half_let_go_of_unfinished_sends_every_byte_then_a_fin() {
    let lb = loopback_pair().await;
    let b = send_budget(5000, 1 << 20);
    for how in [LetGo::Drop, LetGo::Dispose] {
        let handle = open_uni_handle(&lb, &b).await;
        handle.write_bytes(unread_payload()).await.expect("write");
        let mut peer = lb.server.accept_uni().await.expect("accept uni");
        let_go(handle, how);
        let (got, outcome) = read_peer_to_end(&mut peer).await;
        assert_eq!(outcome, Ok(()), "{how:?}");
        assert!(got == unread_payload(), "{how:?}: {} bytes", got.len());
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_finished_uni_send_half_ends_with_a_fin_however_it_is_let_go_of() {
    let lb = loopback_pair().await;
    let b = send_budget(5000, 1 << 20);
    for how in [LetGo::Drop, LetGo::Dispose] {
        for acked in [false, true] {
            let handle = open_uni_handle(&lb, &b).await;
            handle.write_bytes(vec![4, 5]).await.expect("write");
            if acked {
                handle.finish_wait_inner().await.expect("finish");
            } else {
                handle.finish();
            }
            let mut peer = lb.server.accept_uni().await.expect("accept uni");
            let_go(handle, how);
            let (got, outcome) = read_peer_to_end(&mut peer).await;
            assert_eq!(
                (got, outcome),
                (vec![4, 5], Ok(())),
                "{how:?} acked={acked}"
            );
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_bidi_send_half_let_go_of_unfinished_sends_every_byte_then_a_fin() {
    let lb = loopback_pair().await;
    for how in [LetGo::Drop, LetGo::Dispose] {
        for written in [false, true] {
            let (_slot, handle, _peer_send, mut peer_recv) = accepted_server_bidi(&lb).await;
            let sent = if written { unread_payload() } else { vec![] };
            if written {
                handle.write_bytes(sent.clone()).await.expect("write");
            }
            let_go(handle, how);
            let (got, outcome) = read_peer_to_end(&mut peer_recv).await;
            assert_eq!(outcome, Ok(()), "{how:?} written={written}");
            assert!(
                got == sent,
                "{how:?} written={written}: {} bytes",
                got.len()
            );
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_finished_bidi_send_half_ends_with_a_fin_however_it_is_let_go_of() {
    let lb = loopback_pair().await;
    for how in [LetGo::Drop, LetGo::Dispose] {
        for acked in [false, true] {
            let (_slot, handle, _peer_send, mut peer_recv) = accepted_server_bidi(&lb).await;
            handle.write_bytes(vec![7]).await.expect("write");
            if acked {
                handle.finish_wait_inner().await.expect("finish");
            } else {
                handle.finish().expect("finish");
            }
            let_go(handle, how);
            let (got, outcome) = read_peer_to_end(&mut peer_recv).await;
            assert_eq!((got, outcome), (vec![7], Ok(())), "{how:?} acked={acked}");
        }
    }
}

/// Never handed to JS: the peer reads the session ending, not a reset.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_undelivered_bidi_send_half_is_reset_as_session_gone() {
    let lb = loopback_pair().await;
    let (_slot, handle, _peer_send, mut peer_recv) = accepted_server_bidi(&lb).await;
    let handle = handle.pending_delivery();
    drop(handle);
    let (_, outcome) = read_peer_to_end(&mut peer_recv).await;
    assert_eq!(outcome, Err(StreamFault::Code("E_SESSION_CLOSED")));
}

/// A drained stream still answers with a clean FIN.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_discarded_incoming_bidi_stream_finishes_its_reply() {
    let lb = loopback_pair().await;
    let (mut peer_send, mut peer_recv) = lb
        .client
        .open_bi()
        .await
        .expect("open")
        .await
        .expect("bidi");
    peer_send.write_all(&[1]).await.expect("announce");
    let (send, recv) =
        tokio::time::timeout(std::time::Duration::from_secs(5), lb.server.accept_bi())
            .await
            .expect("the server sees the stream")
            .expect("accept");
    let (_slot, guard) = server_slot(true);
    let mut handle =
        BidiStream::new_deferred(recv, send, guard, None, BridgeRuntime::server_for_tests(0));
    peer_send.finish().await.expect("peer finish");
    let mut scratch = vec![0u8; 64];
    tokio::time::timeout(
        std::time::Duration::from_secs(5),
        handle.discard_incoming(&mut scratch),
    )
    .await
    .expect("drained in time")
    .expect("drain");
    drop(handle);
    let (got, outcome) = read_peer_to_end(&mut peer_recv).await;
    assert_eq!((got, outcome), (vec![], Ok(())));
}

/// Session-end disposal runs once the connection has closed: letting go of
/// an unfinished send half then puts nothing on the wire, neither a reset
/// nor the FIN it gets on a live connection.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn letting_go_after_the_connection_closed_sends_nothing() {
    for how in [LetGo::Drop, LetGo::Dispose] {
        // A budget per round: the first round's closed connection ends the
        // session the budget belongs to, and a write on it then fails.
        let b = send_budget(5000, 1 << 20);
        let lb = loopback_pair().await;
        let uni = open_uni_handle(&lb, &b).await;
        uni.write_bytes(vec![1]).await.expect("write");
        let (_slot, bidi, _peer_send, _peer_recv) = accepted_server_bidi(&lb).await;
        let (_slot2, written, _peer_send2, _peer_recv2) = accepted_server_bidi(&lb).await;
        written.write_bytes(vec![2]).await.expect("write");
        lb.client.close(0u32.into(), b"bye");
        lb.server.close(0u32.into(), b"bye");
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            lb.client.closed().await;
            lb.server.closed().await;
        })
        .await
        .expect("closed in time");
        let sent = || {
            (
                resets_sent(&lb.client),
                resets_sent(&lb.server),
                stream_frames_sent(&lb.client),
                stream_frames_sent(&lb.server),
            )
        };
        let before = sent();
        let_go(uni, how);
        let_go(bidi, how);
        let_go(written, how);
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        assert_eq!(sent(), before, "{how:?}");
        assert_eq!((before.0, before.1), (0, 0), "{how:?}");
    }
}

/// A send half whose bridge sat idle when the connection closed reports the
/// session's end: a write after it fails with E_SESSION_CLOSED instead of
/// resolving, and so does one after the handle was disposed (it used to find
/// the queue closed with no cause and report E_STREAM_RESET).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_idle_send_half_reports_the_connection_closing_as_the_session_ending() {
    let b = send_budget(5000, 1 << 20);
    let lb = loopback_pair().await;
    let uni = open_uni_handle(&lb, &b).await;
    uni.write_bytes(vec![1]).await.expect("write");
    let (_slot, bidi, _peer_send, _peer_recv) = accepted_server_bidi(&lb).await;
    bidi.write_bytes(vec![2]).await.expect("write");
    lb.client.close(0u32.into(), b"bye");
    lb.server.close(0u32.into(), b"bye");
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        lb.client.closed().await;
        lb.server.closed().await;
    })
    .await
    .expect("closed in time");
    // The bridges see the close on their own runtime.
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    let reason = |r: WtResult<()>| r.map_err(|e| e.to_string());
    let closed = Err("E_SESSION_CLOSED".to_string());
    assert_eq!(reason(uni.write_bytes(vec![3]).await), closed, "uni");
    assert_eq!(reason(bidi.write_bytes(vec![3]).await), closed, "bidi");
    uni.dispose();
    bidi.dispose();
    assert_eq!(
        reason(uni.write_bytes(vec![4]).await),
        closed,
        "disposed uni"
    );
    assert_eq!(
        reason(bidi.write_bytes(vec![4]).await),
        closed,
        "disposed bidi"
    );
}

fn stops_sent(conn: &wtransport::Connection) -> u64 {
    conn.quic_connection().stats().frame_tx.stop_sending
}

/// Write until the peer's STOP_SENDING fails a write, within a bound.
async fn peer_write_fault(send: &mut wtransport::SendStream) -> StreamFault {
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            if let Err(e) = send.write_all(&[0; 1024]).await {
                return StreamFault::from_write(&e);
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the peer's write fails within 5s")
}

/// A stream still in the accept queue when its session ends never reached
/// the application: its receive half is stopped with WT_SESSION_GONE (§6),
/// once, which the peer reads as the session ending. Quinn's drop of the
/// unread half used to stop it with a raw 0, read as E_STOP_SENDING code 0.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_undelivered_receive_half_is_stopped_with_session_gone() {
    let lb = loopback_pair().await;
    let timeout = std::time::Duration::from_secs(5);
    let mut peer_uni = lb
        .client
        .open_uni()
        .await
        .expect("open")
        .await
        .expect("uni");
    peer_uni.write_all(&[1]).await.expect("announce");
    let recv = tokio::time::timeout(timeout, lb.server.accept_uni())
        .await
        .expect("the server sees the uni stream")
        .expect("accept");
    let (_uni_slot, guard) = server_slot(false);
    drop(UniRecvStream::new_deferred(
        recv,
        guard,
        None,
        BridgeRuntime::server_for_tests(0),
    ));

    let (mut peer_send, mut peer_recv) = lb
        .client
        .open_bi()
        .await
        .expect("open")
        .await
        .expect("bidi");
    peer_send.write_all(&[1]).await.expect("announce");
    let (send, recv) = tokio::time::timeout(timeout, lb.server.accept_bi())
        .await
        .expect("the server sees the bidi stream")
        .expect("accept");
    let (_bidi_slot, guard) = server_slot(true);
    drop(BidiStream::new_deferred(
        recv,
        send,
        guard,
        None,
        BridgeRuntime::server_for_tests(0),
    ));

    let gone = StreamFault::Code("E_SESSION_CLOSED");
    assert_eq!(peer_write_fault(&mut peer_uni).await, gone, "uni");
    assert_eq!(peer_write_fault(&mut peer_send).await, gone, "bidi send");
    assert_eq!(
        read_peer_to_end(&mut peer_recv).await,
        (vec![], Err(gone)),
        "bidi recv"
    );
    assert_eq!(stops_sent(&lb.server), 2);
}

/// The control for the test above: on a live connection the same let-go
/// does put a FIN on the wire, and no reset, for a written uni half and an
/// unwritten bidi one.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn letting_go_on_a_live_connection_sends_a_fin_and_no_reset() {
    let lb = loopback_pair().await;
    let b = send_budget(5000, 1 << 20);
    let uni = open_uni_handle(&lb, &b).await;
    uni.write_bytes(vec![1]).await.expect("write");
    let mut peer = lb.server.accept_uni().await.expect("accept uni");
    read_peer_exactly(&mut peer, 1).await;
    let (_slot, bidi, _peer_send, mut peer_recv) = accepted_server_bidi(&lb).await;
    let before = (
        stream_frames_sent(&lb.client),
        stream_frames_sent(&lb.server),
    );
    drop(uni);
    bidi.dispose();
    wait_until("both FINs sent", || {
        stream_frames_sent(&lb.client) > before.0 && stream_frames_sent(&lb.server) > before.1
    })
    .await;
    assert_eq!(read_peer_to_end(&mut peer).await, (vec![], Ok(())));
    assert_eq!(read_peer_to_end(&mut peer_recv).await, (vec![], Ok(())));
    assert_eq!((resets_sent(&lb.client), resets_sent(&lb.server)), (0, 0));
}

// ----- the session's end and parked writes ------------------------------

/// A send budget whose session's send half holds 512 bytes, and a chunk of
/// another stream of the same session that fills it.
fn session_full_of_a_sibling_chunk() -> (StreamBudget, SendChunk) {
    let budget = StreamBudget {
        max_session: 1024,
        ..send_budget(30_000, 1 << 20)
    };
    let reservation = budget.for_send().try_reserve_send(512).ok();
    assert!(reservation.is_some());
    (budget, SendChunk::new(vec![0u8; 512], reservation))
}

/// The interleaving behind a write that resolved after its session ended: a
/// write parked on the session's budget is granted the bytes a sibling's
/// failed chunk frees. The sibling's bridge marks the end before the chunk
/// drops, so the parked write fails with E_SESSION_CLOSED and queues nothing.
#[tokio::test(flavor = "current_thread")]
async fn a_write_granted_bytes_the_sessions_end_freed_fails_with_session_closed() {
    let (budget, sibling_chunk) = session_full_of_a_sibling_chunk();
    let (tx, mut rx) = mpsc::channel::<StreamCmd>(STREAM_CHANNEL_CAPACITY);
    let handle = UniSendStream::new_with_budget(tx, Some(budget.clone()));
    let write = handle.write_bytes(vec![1u8; 256]);
    tokio::pin!(write);
    assert!(
        tokio::time::timeout(std::time::Duration::from_millis(100), &mut write)
            .await
            .is_err(),
        "the write parks on the full session budget"
    );

    sibling_chunk.end_session();
    drop(sibling_chunk);
    let outcome = tokio::time::timeout(std::time::Duration::from_secs(1), write)
        .await
        .expect("the write settles");
    assert_eq!(
        outcome.map_err(|e| e.to_string()),
        Err("E_SESSION_CLOSED".to_string())
    );
    assert!(rx.try_recv().is_err(), "nothing was queued");
    assert_eq!(
        queued_send_bytes(&budget),
        (0, 0),
        "the grant was given back"
    );
}

/// The control: the same bytes freed while the session lives admit the write.
#[tokio::test(flavor = "current_thread")]
async fn a_write_granted_bytes_freed_before_the_end_still_resolves() {
    let (budget, sibling_chunk) = session_full_of_a_sibling_chunk();
    let (tx, mut rx) = mpsc::channel::<StreamCmd>(STREAM_CHANNEL_CAPACITY);
    let handle = UniSendStream::new_with_budget(tx, Some(budget));
    let write = handle.write_bytes(vec![1u8; 256]);
    tokio::pin!(write);
    assert!(
        tokio::time::timeout(std::time::Duration::from_millis(100), &mut write)
            .await
            .is_err(),
        "the write parks on the full session budget"
    );

    drop(sibling_chunk);
    let outcome = tokio::time::timeout(std::time::Duration::from_secs(1), write)
        .await
        .expect("the write settles");
    assert!(outcome.is_ok());
    assert!(matches!(rx.try_recv(), Ok(StreamCmd::Data(_))));
}

/// The session's end alone ends a write parked on the budget, long before its
/// backpressure deadline, with nothing freed.
#[tokio::test(flavor = "current_thread")]
async fn the_sessions_end_wakes_a_write_parked_on_the_budget() {
    let (budget, _sibling_chunk) = session_full_of_a_sibling_chunk();
    let (tx, _rx) = mpsc::channel::<StreamCmd>(STREAM_CHANNEL_CAPACITY);
    let handle = UniSendStream::new_with_budget(tx, Some(budget.clone()));
    let write = handle.write_bytes(vec![1u8; 256]);
    tokio::pin!(write);
    assert!(
        tokio::time::timeout(std::time::Duration::from_millis(100), &mut write)
            .await
            .is_err(),
        "the write parks on the full session budget"
    );

    budget.session_metrics.lifecycle.close();
    let outcome = tokio::time::timeout(std::time::Duration::from_secs(1), write)
        .await
        .expect("the end settles the write");
    assert_eq!(
        outcome.map_err(|e| e.to_string()),
        Err("E_SESSION_CLOSED".to_string())
    );
}

/// A write parked on a full command queue whose chunk goes in only after the
/// session ended does not resolve either: the queue took bytes no bridge
/// will send.
#[tokio::test(flavor = "current_thread")]
async fn a_write_whose_chunk_went_in_after_the_end_fails_with_session_closed() {
    let budget = send_budget(30_000, 1 << 20);
    let (tx, mut rx) = parked_bridge_queue();
    let handle = UniSendStream::new_with_budget(tx, Some(budget.clone()));
    let write = handle.write_bytes(vec![1u8; 256]);
    tokio::pin!(write);
    assert!(
        tokio::time::timeout(std::time::Duration::from_millis(100), &mut write)
            .await
            .is_err(),
        "the write parks on the full queue"
    );

    budget.session_metrics.lifecycle.close();
    rx.recv().await.expect("a queued command");
    let outcome = tokio::time::timeout(std::time::Duration::from_secs(1), write)
        .await
        .expect("the write settles");
    assert_eq!(
        outcome.map_err(|e| e.to_string()),
        Err("E_SESSION_CLOSED".to_string())
    );
}

/// A write bridge whose write fails because the connection closed marks the
/// session ended: it may be the first to learn of it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_bridge_whose_write_the_connection_closing_failed_marks_the_session_ended() {
    let b = send_budget(5000, 8 << 20);
    let lb = loopback_pair().await;
    let uni = open_uni_handle(&lb, &b).await;
    // More than the peer's flow-control window: the bridge stays in write_all.
    uni.write_bytes(vec![1u8; 4 << 20]).await.expect("queued");
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    assert!(!b.session_metrics.lifecycle.is_closed());

    lb.server.close(0u32.into(), b"bye");
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while !b.session_metrics.lifecycle.is_closed() {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the bridge marks the session ended");
    let reason = uni.write_bytes(vec![2]).await.map_err(|e| e.to_string());
    assert_eq!(reason, Err("E_SESSION_CLOSED".to_string()));
}

/// A peer that stops one stream with the raw WT_SESSION_GONE code while the
/// connection stays open fails that stream with E_SESSION_CLOSED, but the
/// session is not over: only a connection that closed ends it from a bridge.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_bridge_the_peer_stopped_with_session_gone_leaves_the_session_open() {
    let b = send_budget(5000, 8 << 20);
    let lb = loopback_pair().await;
    let uni = open_uni_handle(&lb, &b).await;
    // More than the peer's flow-control window: the bridge stays in write_all.
    uni.write_bytes(vec![1u8; 4 << 20]).await.expect("queued");
    let mut peer = lb.server.accept_uni().await.expect("accept uni");
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    peer.quic_stream_mut()
        .stop(0x170d_7b68u32.into())
        .expect("peer stop");

    let reason = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            if let Err(e) = uni.write_bytes(vec![2]).await {
                return e.to_string();
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the stopped stream fails");
    assert_eq!(reason, "E_SESSION_CLOSED");
    assert!(!b.session_metrics.lifecycle.is_closed());
    assert!(lb.client.quic_connection().close_reason().is_none());
}

/// A stop racing the start of a direct read still reaches the peer. The read
/// used to test the abort flag before arming its abort waiter: a stop landing
/// between the two was missed, and the read then waited on the peer with the
/// stream in hand, so no STOP_SENDING was ever sent.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_stop_racing_the_start_of_a_direct_read_reaches_the_peer() {
    let lb = loopback_pair().await;
    let timeout = std::time::Duration::from_secs(5);
    for round in 0..4000u32 {
        let mut peer = lb
            .client
            .open_uni()
            .await
            .expect("open")
            .await
            .expect("uni");
        peer.write_all(&[1]).await.expect("first byte");
        let recv = tokio::time::timeout(timeout, lb.server.accept_uni())
            .await
            .expect("the server sees the uni stream")
            .expect("accept");
        let (_slot, guard) = server_slot(false);
        let handle = Arc::new(UniRecvStream::new_deferred(
            recv,
            guard,
            None,
            BridgeRuntime::server_for_tests(0),
        ));
        handle.read_inner().await.expect("read").expect("data");

        let reader = Arc::clone(&handle);
        let read = tokio::spawn(async move { reader.read_inner().await.map(|_| ()) });
        let stopper = Arc::clone(&handle);
        let stop = tokio::task::spawn_blocking(move || {
            // Sweep the stop across the read's first few hundred nanoseconds.
            for _ in 0..(round % 64) {
                std::hint::spin_loop();
            }
            stopper.stop_sending(9)
        });
        stop.await.expect("join").expect("stop");
        let stopped = tokio::time::timeout(timeout, peer.stopped()).await;
        assert!(
            matches!(&stopped, Ok(wtransport::error::StreamWriteError::Stopped(code)) if code.into_inner() == 9),
            "round {round}: expected STOP_SENDING(9), got {stopped:?}"
        );
        let _ = tokio::time::timeout(timeout, read)
            .await
            .expect("the read ends")
            .expect("reader task did not panic");
    }
}

/// An idle send half answers the peer's STOP_SENDING with RESET_STREAM
/// carrying the peer's own code as it came on the wire. An application code
/// round-trips; WT_SESSION_GONE stays the bare QUIC code rather than being
/// mapped into the application range as if an application had chosen it.
#[test]
fn a_stop_is_answered_with_the_peers_own_wire_code() {
    use super::bridges_write::stop_answer_code;
    use wtransport::proto::application_error;
    let gone = wtransport::quinn::VarInt::from_u32(crate::stream_fault::WT_SESSION_GONE);
    assert_eq!(stop_answer_code(gone), gone);
    let app = wtransport::quinn::VarInt::from_u64(application_error::remap(43).into_inner())
        .expect("varint");
    assert_eq!(stop_answer_code(app), app);
}

#[derive(Clone, Copy)]
enum FinishReply {
    Dropped,
    Success,
    Error,
}

async fn check_finish_reply(
    waiter: impl std::future::Future<Output = WtResult<()>>,
    mut rx: mpsc::Receiver<StreamCmd>,
    state: WriteErrorSlot,
    fault: Option<StreamFault>,
    reply: FinishReply,
    expected: std::result::Result<(), &'static str>,
) {
    tokio::pin!(waiter);
    assert!(poll_once(waiter.as_mut()).is_none());
    let StreamCmd::FinishWithAck(done) = rx.try_recv().expect("FIN queued") else {
        panic!("expected acknowledgement sender")
    };
    // The bridge records a terminal fault before draining pending commands.
    if let Some(reason) = fault {
        state.record_fault(reason);
    }
    match reply {
        FinishReply::Dropped => drop(done),
        FinishReply::Success => done.send(Ok(())).unwrap(),
        FinishReply::Error => done.send(Err(StreamFault::PeerStopped(42))).unwrap(),
    }
    let outcome = tokio::time::timeout(std::time::Duration::from_secs(1), waiter)
        .await
        .expect("finish must settle")
        .map_err(|error| error.to_string());
    assert_eq!(outcome, expected.map_err(String::from));
}

#[tokio::test]
async fn finish_ack_preserves_the_bridge_fault_only_when_the_reply_is_lost() {
    let closed = Some(StreamFault::Code("E_SESSION_CLOSED"));
    for (fault, reply, expected) in [
        (None, FinishReply::Dropped, Err("E_STREAM_RESET")),
        (
            Some(StreamFault::PeerStopped(41)),
            FinishReply::Dropped,
            Err("E_STOP_SENDING: stream stopped by peer (code 41)"),
        ),
        (closed, FinishReply::Dropped, Err("E_SESSION_CLOSED")),
        (closed, FinishReply::Success, Ok(())),
        (
            closed,
            FinishReply::Error,
            Err("E_STOP_SENDING: stream stopped by peer (code 42)"),
        ),
    ] {
        let (tx, rx) = mpsc::channel(1);
        let state = WriteState::new(BridgeRuntime::server_for_tests(0));
        let uni = UniSendStream::new_with_budget_and_slot(tx, None, state.clone());
        check_finish_reply(uni.finish_wait_inner(), rx, state, fault, reply, expected).await;

        let (tx, rx) = mpsc::channel(1);
        let (_read_tx, read_rx) = mpsc::channel(1);
        let (stop_tx, _stop_rx) = oneshot::channel();
        let bidi = BidiStream::new(read_rx, tx, stop_tx);
        let state = bidi.write_state_or_init().expect("bidi write state");
        check_finish_reply(bidi.finish_wait_inner(), rx, state, fault, reply, expected).await;
    }
}

#[tokio::test]
async fn pending_sink_exit_times_out_before_observing_the_sticky_signal() {
    let sink = Arc::new(sink_ref::ActiveSink {
        stop: Arc::new(crate::stream_sink::SinkStop::new()),
        exited: Arc::new(crate::stream_sink::SinkStop::new()),
        counters: Arc::default(),
    });
    assert!(!wait_sink_exit(sink.clone(), 1.0).await);
    sink.exited.fire();
    assert!(wait_sink_exit(sink, 0.0).await);
}

/// A direct addon caller may pass `Infinity`. The cast saturates to
/// `u64::MAX` ms, about 1.8e16 s, which an `Instant` holds on every platform
/// (i64 seconds on Unix, a `Duration` on Windows), so the wait runs until the
/// sink exits.
#[tokio::test]
async fn an_unbounded_sink_exit_wait_ends_at_the_exit() {
    let sink = Arc::new(sink_ref::ActiveSink {
        stop: Arc::new(crate::stream_sink::SinkStop::new()),
        exited: Arc::new(crate::stream_sink::SinkStop::new()),
        counters: Arc::default(),
    });
    let waiter = tokio::spawn(wait_sink_exit(sink.clone(), f64::INFINITY));
    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    assert!(
        !waiter.is_finished(),
        "an unbounded wait ended before the exit"
    );
    sink.exited.fire();
    let exited = tokio::time::timeout(std::time::Duration::from_secs(5), waiter)
        .await
        .expect("the wait ends at the exit")
        .expect("an Infinity timeout panicked the wait");
    assert!(exited);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn batch_eof_starts_the_idle_send_watch_for_a_lazy_bidi() {
    let lb = loopback_pair().await;
    let (_slot, handle, mut peer_send, _peer_recv) = accepted_server_bidi(&lb).await;
    assert_eq!(Arc::strong_count(&handle.lazy_send_stream), 1);
    tokio::time::timeout(std::time::Duration::from_secs(5), peer_send.finish())
        .await
        .expect("bounded FIN")
        .expect("peer FIN");
    let terminal = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        handle.read_batch_inner(4096),
    )
    .await
    .expect("bounded batch")
    .expect("batch");
    assert!(terminal.is_none());
    assert_eq!(Arc::strong_count(&handle.lazy_send_stream), 2);
    handle.dispose();
}

#[test]
fn live_bidi_counter_is_released_once_even_after_explicit_release_and_drop() {
    if std::env::var_os("WT_TEST_DIAGNOSTIC_CHILD").is_none() {
        crate::test_support::diagnostic_child(false);
        return;
    }
    let before = LIVE_BIDI_HANDLES.load(Ordering::Acquire);
    let handle = BidiStream::new(mpsc::channel(1).1, mpsc::channel(1).0, oneshot::channel().0);
    assert_eq!(LIVE_BIDI_HANDLES.load(Ordering::Acquire), before + 1);
    handle.release_live_counter();
    assert_eq!(LIVE_BIDI_HANDLES.load(Ordering::Acquire), before);
    handle.release_live_counter();
    drop(handle);
    assert_eq!(LIVE_BIDI_HANDLES.load(Ordering::Acquire), before);
}

#[tokio::test(start_paused = true)]
async fn full_receive_budget_waits_until_its_deadline() {
    let count = Arc::new(AtomicU64::new(0));
    let b = budget(&count);
    assert!(b.try_reserve(b.max_stream));
    let start = tokio::time::Instant::now();
    let result = tokio::time::timeout(std::time::Duration::from_secs(2), b.reserve_or_wait(1))
        .await
        .expect("bounded budget wait");
    assert!(!result);
    assert_eq!(start.elapsed(), std::time::Duration::from_secs(1));
    assert_eq!(count.load(Ordering::Acquire), b.max_stream);
    b.release(b.max_stream);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn direct_batch_requires_exclusive_ownership_and_restores_the_deferred_reader() {
    use super::read_single::ReadHandle;
    use crate::read_ownership::ReadOwnershipState;
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        let lb = loopback_pair().await;
        let (mut peer, _recv) = lb.client.open_bi().await.unwrap().await.unwrap();
        peer.write_all(&[9]).await.unwrap();
        let (send, recv) = lb.server.accept_bi().await.unwrap();
        let (_slot, guard) = server_slot(true);
        let handle =
            BidiStream::new_deferred(recv, send, guard, None, BridgeRuntime::server_for_tests(0));
        let count = Arc::new(AtomicU64::new(0));
        *handle.budget.lock().unwrap() = BudgetSlot::Installed(budget(&count));
        assert!(handle.read_ownership.begin_direct_read());
        assert!(
            read_deferred_direct_batch(handle.direct_ctx(), 8)
                .await
                .unwrap()
                .is_none()
        );
        assert_eq!(
            handle.read_ownership.state(),
            ReadOwnershipState::DirectReadActive
        );
        handle.read_ownership.end_direct_read_keep();
        let batch = read_deferred_direct_batch(handle.direct_ctx(), 8)
            .await
            .unwrap()
            .expect("direct path")
            .expect("data");
        assert_eq!(batch.to_contiguous(), vec![9]);
        assert_eq!(count.load(Ordering::Acquire), 1);
        assert_eq!(handle.read_ownership.state(), ReadOwnershipState::Deferred);
        assert!(handle.deferred_recv.lock().unwrap().is_some());
        drop(batch);
        assert_eq!(count.load(Ordering::Acquire), 0);
        handle.read_aborted.store(true, Ordering::Release);
        let err = read_deferred_direct_batch(handle.direct_ctx(), 8)
            .await
            .err()
            .expect("pre-existing stop");
        assert_eq!(err.to_string(), "E_STREAM_RESET");
        assert_eq!(handle.read_ownership.state(), ReadOwnershipState::Consumed);
        handle.dispose();
    })
    .await
    .expect("bounded direct read");
}

/// A direct read whose bytes wait for receive budget used to ignore a stop
/// until that budget freed or the backpressure deadline passed.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stop_ends_a_direct_read_that_waits_for_budget() {
    use super::read_single::ReadHandle;
    let bound = std::time::Duration::from_secs(3);
    let lb = loopback_pair().await;
    for batched in [false, true] {
        let opening = lb.client.open_bi().await.expect("open");
        let (mut peer, _recv) = opening.await.expect("bidi");
        peer.write_all(&[7; 8]).await.expect("write");
        let accepted = tokio::time::timeout(bound, lb.server.accept_bi()).await;
        let (send, recv) = accepted.expect("accepted in time").expect("accept");
        let (_slot, guard) = server_slot(true);
        let handle = Arc::new(BidiStream::new_deferred(
            recv,
            send,
            guard,
            None,
            BridgeRuntime::server_for_tests(0),
        ));
        let queued = Arc::new(AtomicU64::new(0));
        let full = StreamBudget {
            backpressure_timeout_ms: 60_000,
            ..budget(&queued)
        };
        let held = full.max_stream;
        assert!(full.try_reserve(held), "the stream budget is full");
        *handle.budget.lock().unwrap() = BudgetSlot::Installed(full);

        let reader = Arc::clone(&handle);
        let read = tokio::spawn(async move {
            if batched {
                let batch = read_deferred_direct_batch(reader.direct_ctx(), 8).await;
                batch.map(|_| ())
            } else {
                reader.read_inner().await.map(|_| ())
            }
        });
        // The bytes are already here, so the read is soon at the budget.
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        assert!(!read.is_finished(), "the read waits for budget");
        handle.stop_sending(9).expect("stop");
        let outcome = tokio::time::timeout(bound, read)
            .await
            .expect("a stop ends the waiting read")
            .expect("reader task");
        assert_eq!(outcome.unwrap_err().to_string(), "E_STREAM_RESET");
        let stopped = tokio::time::timeout(bound, peer.stopped()).await;
        assert!(
            matches!(&stopped, Ok(wtransport::error::StreamWriteError::Stopped(code)) if code.into_inner() == 9),
            "the peer hears the stop, got {stopped:?}"
        );
        assert_eq!(
            queued.load(Ordering::Acquire),
            held,
            "the abandoned read holds no budget"
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn live_deferred_uni_installs_one_receiver_even_when_ensured_twice() {
    let lb = loopback_pair().await;
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        let mut peer = lb.client.open_uni().await.unwrap().await.unwrap();
        peer.write_all(&[0x42]).await.unwrap();
        let recv = lb.server.accept_uni().await.unwrap();
        let (_slot, guard) = server_slot(false);
        let handle =
            UniRecvStream::new_deferred(recv, guard, None, BridgeRuntime::server_for_tests(0));
        assert!(handle.read_rx.lock().unwrap().is_none());
        handle.ensure_deferred_read_bridge().await.unwrap();
        let installed = handle
            .read_rx
            .lock()
            .unwrap()
            .clone()
            .expect("installed receive bridge");
        handle.ensure_deferred_read_bridge().await.unwrap();
        assert!(Arc::ptr_eq(
            &installed,
            handle.read_rx.lock().unwrap().as_ref().unwrap()
        ));
        let chunk = installed
            .lock()
            .await
            .recv()
            .await
            .expect("first peer chunk");
        assert_eq!(chunk.take(), vec![0x42]);
    })
    .await
    .expect("deferred uni bridge must deliver the first peer chunk");
}

#[tokio::test]
async fn read_group_selects_the_requested_read_and_forwards_the_batch_budget() {
    use std::cell::{Cell, RefCell};
    use std::future::ready;
    use std::time::Duration;

    // The same EOF can arrive via either path. Observe the actual read calls.
    for (budget, singles, batches) in [(0, 1, vec![]), (1, 0, vec![1]), (12345, 0, vec![12345])] {
        let group = crate::read_group::ReadGroup::new();
        group.prepare(7, 65536).unwrap();
        let single_calls = Cell::new(0);
        let batch_calls = RefCell::new(Vec::new());
        let feed = read_feed::feed_read_group(
            group.id(),
            7,
            budget,
            || {
                single_calls.set(single_calls.get() + 1);
                ready(Ok(None))
            },
            |limit| {
                batch_calls.borrow_mut().push(limit);
                ready(Ok(None))
            },
        );
        let result = tokio::time::timeout(Duration::from_secs(3), feed)
            .await
            .expect("EOF must terminate the feeder");
        assert!(result.is_ok(), "budget {budget}: {result:?}");
        assert_eq!(single_calls.get(), singles, "budget {budget}");
        assert_eq!(batch_calls.into_inner(), batches, "budget {budget}");
        assert_eq!(group.live_keys(), 0, "budget {budget}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn only_a_successful_sink_handoff_arms_the_idle_send_watch() {
    use crate::stream_sink::SinkOpened;

    let lb = loopback_pair().await;
    let (_slot, handle) = deferred_server_bidi(&lb).await;
    handle.watch_after_sink_open(&Err("E_SINK_LIMIT".into()));
    assert!(
        handle.idle_send_watch.lock().unwrap().is_none(),
        "refused sink leaves the reader in charge"
    );
    handle.watch_after_sink_open(&Ok(SinkOpened {
        data_capacity: 1024,
        flags: 0,
        monotonic_anchor_ns: 0,
        wall_anchor_ns: 0,
    }));
    assert!(
        handle.idle_send_watch.lock().unwrap().is_some(),
        "sink handoff must arm the peer stop watcher"
    );
    assert!(handle.write_tx.lock().unwrap().is_none());
    handle.dispose();
    assert!(handle.idle_send_watch.lock().unwrap().is_none());
}

#[test]
fn reset_signals_a_parked_bidi_bridge_without_queue_space() {
    let (tx, rx) = parked_bridge_queue();
    let (_read_tx, read_rx) = mpsc::channel::<StreamChunk>(1);
    let (stop_tx, _stop_rx) = oneshot::channel::<u32>();
    let handle = BidiStream::new(read_rx, tx, stop_tx);
    let state = handle.write_state_or_init().expect("active write bridge");
    assert_eq!(state.abort.code(), None);
    handle.reset(73).expect("out of band reset");
    assert_eq!(
        state.abort.code(),
        Some(73),
        "reset must signal the parked bridge immediately"
    );
    assert_eq!(rx.len(), STREAM_CHANNEL_CAPACITY);
    handle.reset(74).expect("repeat reset");
    assert_eq!(state.abort.code(), Some(73), "first reset wins");
}

#[test]
fn sink_pin_release_requires_producer_exit_even_after_stop() {
    let sink = Arc::new(ActiveSink {
        stop: Arc::new(crate::stream_sink::SinkStop::new()),
        exited: Arc::new(crate::stream_sink::SinkStop::new()),
        counters: Arc::default(),
    });
    let slot = std::sync::Mutex::new(Some(sink.clone()));
    assert!(!sink_memory_is_free(&slot), "pin must outlive the producer");
    sink.stop.fire();
    assert!(!sink_memory_is_free(&slot), "pin must outlive the producer");
    sink.exited.fire();
    assert!(sink_memory_is_free(&slot));
    *slot.lock().unwrap() = None;
    assert!(sink_memory_is_free(&slot), "no sink, nothing to wait for");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn bridge_distinguishes_session_gone_from_same_number_application_reset() {
    check_session_gone_collision(false).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn discard_distinguishes_session_gone_from_same_number_application_reset() {
    check_session_gone_collision(true).await;
}

async fn check_session_gone_collision(discard: bool) {
    tokio::time::timeout(std::time::Duration::from_secs(8), async {
        let lb = loopback_pair().await;
        // The reserved value is special only on the wire. The same number
        // inside the WebTransport application range is an ordinary reset.
        for (code, raw) in [
            (42, false),
            (0x170d_7b68u32, true),
            (0x170d_7b69, false),
            (0x170d_7b68, false),
            (u32::MAX, false),
        ] {
            let mut peer = lb.client.open_uni().await.unwrap().await.unwrap();
            peer.write_all(&[1]).await.unwrap();
            let mut recv = lb.server.accept_uni().await.unwrap();
            let mut first = [0];
            recv.read_exact(&mut first)
                .await
                .expect("read before reset");
            assert_eq!(first, [1]);
            let (_slot, guard) = server_slot(false);
            let mut handle =
                UniRecvStream::new_deferred(recv, guard, None, BridgeRuntime::server_for_tests(0));
            if !discard {
                handle
                    .ensure_deferred_read_bridge()
                    .await
                    .expect("install read bridge");
            }
            if raw {
                peer.quic_stream_mut().reset(code.into()).unwrap();
            } else {
                peer.reset(code).unwrap();
            }
            if discard {
                let error = handle.discard_incoming(&mut [0u8; 16]).await.unwrap_err();
                assert_eq!(
                    error.diagnostic(),
                    if raw {
                        "E_SESSION_CLOSED"
                    } else {
                        "E_STREAM_RESET"
                    },
                    "discard must classify wire reset before unmapping: {code} raw={raw}"
                );
            } else {
                let error = handle
                    .read_inner()
                    .await
                    .expect_err("bridge terminal error");
                let expected = if raw {
                    "E_SESSION_CLOSED".to_string()
                } else {
                    format!("E_STREAM_RESET: stream reset by peer (code {code})")
                };
                assert_eq!(
                    error.to_string(),
                    expected,
                    "bridge must classify wire reset before unmapping: {code} raw={raw}"
                );
            }
        }
    })
    .await
    .expect("bounded session-gone collision checks");
}

/// A second read while the first parks on an empty stream holding it: both
/// read methods are refused with the read-active code and leave the first
/// read, and the reads after it, untouched.
async fn race_a_parked_direct_read<H: read_single::ReadHandle>(
    handle: &H,
    ownership: &crate::read_ownership::ReadOwnership,
    peer: &mut wtransport::SendStream,
) {
    use crate::read_ownership::ReadOwnershipState;
    let first = read_single::read_single(handle);
    tokio::pin!(first);
    assert!(poll_once(first.as_mut()).is_none());
    assert_eq!(ownership.state(), ReadOwnershipState::DirectReadActive);
    let racing = read_single::read_single(handle)
        .await
        .expect_err("a read racing a direct read in flight was not refused");
    assert_eq!(racing.to_string(), "E_SINK_READ_ACTIVE");
    let racing = read_single::read_batch(handle, 64)
        .await
        .err()
        .expect("a batch racing a direct read in flight was not refused");
    assert_eq!(racing.to_string(), "E_SINK_READ_ACTIVE");
    assert_eq!(ownership.state(), ReadOwnershipState::DirectReadActive);

    peer.write_all(&[2]).await.expect("peer write");
    let delivered = tokio::time::timeout(std::time::Duration::from_secs(5), first)
        .await
        .expect("the first read completes")
        .expect("read")
        .expect("data");
    assert_eq!(delivered.as_ref(), &[2]);
    assert_eq!(ownership.state(), ReadOwnershipState::Deferred);
    peer.write_all(&[3]).await.expect("peer write");
    let next = read_single::read_single(handle)
        .await
        .expect("read")
        .expect("data");
    assert_eq!(next.as_ref(), &[3]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_read_racing_a_direct_read_in_flight_reports_read_active() {
    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        let lb = loopback_pair().await;
        let (_slot, bidi, mut bidi_peer, _peer_recv) = accepted_server_bidi(&lb).await;
        race_a_parked_direct_read(&*bidi, &bidi.read_ownership, &mut bidi_peer).await;
        assert!(bidi.read_rx.lock().unwrap().is_none(), "no bidi bridge");
        bidi.dispose();

        let mut uni_peer = lb.client.open_uni().await.unwrap().await.unwrap();
        uni_peer.write_all(&[1]).await.unwrap();
        let recv = lb.server.accept_uni().await.unwrap();
        let (_uni_slot, guard) = server_slot(false);
        let uni =
            UniRecvStream::new_deferred(recv, guard, None, BridgeRuntime::server_for_tests(0));
        let announced = uni.read_inner().await.expect("read").expect("data");
        assert_eq!(announced.as_ref(), &[1]);
        race_a_parked_direct_read(&*uni, &uni.read_ownership, &mut uni_peer).await;
        assert!(uni.read_rx.lock().unwrap().is_none(), "no uni bridge");
    })
    .await
    .expect("bounded");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_bridge_never_takes_a_stream_claimed_by_a_direct_read() {
    use crate::read_ownership::ReadOwnershipState;
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        let lb = loopback_pair().await;
        let (_slot, bidi, _peer_send, _peer_recv) = accepted_server_bidi(&lb).await;
        let mut peer = lb.client.open_uni().await.unwrap().await.unwrap();
        peer.write_all(&[0x42]).await.unwrap();
        let recv = lb.server.accept_uni().await.unwrap();
        let (_uni_slot, guard) = server_slot(false);
        let uni =
            UniRecvStream::new_deferred(recv, guard, None, BridgeRuntime::server_for_tests(0));

        // Claimed but not yet taken out of the slot: the window the bridge's
        // own claim has to close.
        assert!(bidi.read_ownership.begin_direct_read());
        assert!(uni.read_ownership.begin_direct_read());
        let err = bidi
            .ensure_deferred_read_bridge()
            .await
            .expect_err("a bidi bridge took a stream a direct read had claimed");
        assert_eq!(err.to_string(), "E_SINK_READ_ACTIVE");
        let err = uni
            .ensure_deferred_read_bridge()
            .await
            .expect_err("a uni bridge took a stream a direct read had claimed");
        assert_eq!(err.to_string(), "E_SINK_READ_ACTIVE");
        assert!(bidi.deferred_recv.lock().unwrap().is_some());
        assert!(uni.deferred_recv.lock().unwrap().is_some());
        assert!(bidi.read_rx.lock().unwrap().is_none());
        assert!(uni.read_rx.lock().unwrap().is_none());

        bidi.read_ownership.end_direct_read_keep();
        uni.read_ownership.end_direct_read_keep();
        bidi.ensure_deferred_read_bridge()
            .await
            .expect("bidi bridge");
        uni.ensure_deferred_read_bridge().await.expect("uni bridge");
        assert_eq!(bidi.read_ownership.state(), ReadOwnershipState::Bridged);
        assert_eq!(uni.read_ownership.state(), ReadOwnershipState::Bridged);
        assert!(bidi.read_rx.lock().unwrap().is_some());
        let chunk = uni.read_inner().await.expect("read").expect("data");
        assert_eq!(chunk.as_ref(), &[0x42]);
        bidi.dispose();
    })
    .await
    .expect("bounded");
}

fn poison<T>(lock: &std::sync::Mutex<T>) {
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _held = lock.lock().unwrap();
        panic!("poisoning the lock under test");
    }));
    assert!(lock.is_poisoned());
}

#[tokio::test]
async fn a_bridge_that_fails_to_start_never_leaves_the_stream_marked_bridged() {
    use crate::read_ownership::ReadOwnershipState;
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        let lb = loopback_pair().await;
        let (_slot, bidi, _peer_send, _peer_recv) = accepted_server_bidi(&lb).await;
        let mut peer = lb.client.open_uni().await.unwrap().await.unwrap();
        peer.write_all(&[0x42]).await.unwrap();
        let recv = lb.server.accept_uni().await.unwrap();
        let (_uni_slot, guard) = server_slot(false);
        let uni =
            UniRecvStream::new_deferred(recv, guard, None, BridgeRuntime::server_for_tests(0));

        // Before the claim: the stream stays deferred in its slot.
        poison(&bidi.budget);
        let err = bidi
            .ensure_deferred_read_bridge()
            .await
            .expect_err("a poisoned budget must fail the bridge");
        assert_eq!(err.to_string(), "E_INTERNAL: stream budget lock poisoned");
        assert_eq!(
            bidi.read_ownership.state(),
            ReadOwnershipState::Deferred,
            "a failure before the claim left the stream claimed"
        );
        assert!(bidi.deferred_recv.lock().unwrap().is_some());

        // After the claim: the readable half ends instead of reading bridged.
        poison(&uni.read_rx);
        uni.ensure_deferred_read_bridge()
            .await
            .expect_err("a poisoned read slot must fail the bridge");
        assert_eq!(
            uni.read_ownership.state(),
            ReadOwnershipState::Consumed,
            "a failed install left the stream bridged with no bridge"
        );
    })
    .await
    .expect("bounded");
}

#[test]
fn a_split_read_keeps_each_byte_and_its_reservation_on_one_side() {
    for at in 0..=7 {
        let queued = Arc::new(AtomicU64::new(0));
        let budget = budget(&queued);
        let chunk = |bytes: &'static [u8]| {
            assert!(budget.try_reserve(bytes.len() as u64));
            StreamChunk::new(bytes, Some(budget.clone()), bytes.len() as u64)
        };
        let mut front = CoalescedChunks::new(vec![chunk(b"abc"), chunk(b"d"), chunk(b"efg")]);
        let behind = front.split_off(at);
        assert_eq!(front.to_contiguous(), b"abcdefg"[..at]);
        assert_eq!(front.total_bytes(), at);
        assert_eq!(behind.is_none(), at == 7);
        if let Some(behind) = behind {
            assert_eq!(behind.to_contiguous(), b"abcdefg"[at..]);
            assert_eq!(behind.total_bytes(), 7 - at);
            drop(front);
            assert_eq!(queued.load(Ordering::Acquire), 7 - at as u64);
            drop(behind);
        } else {
            drop(front);
        }
        assert_eq!(queued.load(Ordering::Acquire), 0);
    }
}
