use super::{
    BacklogTaker, EventSink, TsfnBacklog, hand_over, spawn_event_batcher, tsfn_backlog_limit,
};
use std::collections::VecDeque;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

type Delivered = Arc<Mutex<Vec<Vec<u32>>>>;

/// A delivery that records batches and signals when the batcher drops it.
fn recorder() -> (
    Delivered,
    tokio::sync::oneshot::Receiver<()>,
    impl FnMut(Vec<u32>) + Send + 'static,
) {
    let delivered: Delivered = Arc::default();
    let (dropped_tx, dropped_rx) = tokio::sync::oneshot::channel::<()>();
    let sink = Arc::clone(&delivered);
    let deliver = move |batch: Vec<u32>| {
        let _held_until_the_task_ends = &dropped_tx;
        sink.lock().unwrap().push(batch);
    };
    (delivered, dropped_rx, deliver)
}

#[tokio::test]
async fn the_task_flushes_what_is_queued_and_ends_when_every_sender_drops() {
    let (delivered, dropped, deliver) = recorder();
    let tx = spawn_event_batcher(&tokio::runtime::Handle::current(), 8, 2, 10_000, deliver);
    let second = tx.clone();
    for n in 1..=5 {
        tx.try_send(n).unwrap();
    }
    drop(tx);
    drop(second);
    // The flush interval is far away: only the senders dropping can end it.
    tokio::time::timeout(std::time::Duration::from_secs(2), dropped)
        .await
        .expect("the batcher ended and released its delivery")
        .unwrap_err();
    let batches = delivered.lock().unwrap().clone();
    assert!(
        batches.iter().all(|b| !b.is_empty() && b.len() <= 2),
        "{batches:?}"
    );
    assert_eq!(batches.concat(), vec![1, 2, 3, 4, 5]);
}

#[tokio::test(start_paused = true)]
async fn a_partial_batch_is_delivered_at_the_flush_interval() {
    let (delivered, _dropped, deliver) = recorder();
    let tx = spawn_event_batcher(&tokio::runtime::Handle::current(), 8, 32, 10, deliver);
    tx.try_send(7).unwrap();
    // A vacant channel slot proves the worker consumed the first item.
    for _ in 0..32 {
        if tx.capacity() == 8 {
            break;
        }
        tokio::task::yield_now().await;
    }
    assert_eq!(tx.capacity(), 8);
    tokio::time::advance(std::time::Duration::from_millis(9)).await;
    tokio::task::yield_now().await;
    assert!(delivered.lock().unwrap().is_empty());
    tokio::time::advance(std::time::Duration::from_millis(1)).await;
    for _ in 0..32 {
        if !delivered.lock().unwrap().is_empty() {
            break;
        }
        tokio::task::yield_now().await;
    }
    assert_eq!(*delivered.lock().unwrap(), vec![vec![7]]);
    drop(tx);
}

#[test]
fn the_channel_holds_exactly_its_capacity() {
    let (_delivered, _dropped, deliver) = recorder();
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .unwrap();
    // Spawned on a runtime nobody drives, so nothing is drained.
    let tx = spawn_event_batcher(rt.handle(), 3, 32, 10, deliver);
    for n in 0..3 {
        tx.try_send(n).unwrap();
    }
    assert!(matches!(
        tx.try_send(3),
        Err(tokio::sync::mpsc::error::TrySendError::Full(3))
    ));
    drop(tx);
    drop(rt);
}

#[tokio::test]
async fn closing_an_empty_event_batcher_never_delivers_an_empty_batch() {
    let (delivered, dropped, deliver) = recorder();
    let tx = spawn_event_batcher(&tokio::runtime::Handle::current(), 8, 2, 10000, deliver);
    drop(tx);
    tokio::time::timeout(std::time::Duration::from_secs(2), dropped)
        .await
        .expect("batcher exit")
        .expect_err("delivery guard dropped");
    assert!(delivered.lock().unwrap().is_empty());
}

#[test]
fn the_backlog_limit_is_one_channel_of_full_batches() {
    assert_eq!(tsfn_backlog_limit(512, 64), 8, "server sessions");
    assert_eq!(tsfn_backlog_limit(512, 128), 4, "server log");
    assert_eq!(tsfn_backlog_limit(64, 32), 2, "client log");
    assert_eq!(tsfn_backlog_limit(3, 32), 1, "never zero");
}

/// A JS callback whose event loop runs only when the test says so: batches
/// wait in `queue`, as in napi's queue, until `take_one` converts them.
struct StalledJs {
    backlog: Arc<TsfnBacklog>,
    queue: Arc<Mutex<VecDeque<Vec<u32>>>>,
}

impl EventSink<u32> for StalledJs {
    fn deliver(&mut self, batch: Vec<u32>) {
        let queue = Arc::clone(&self.queue);
        let status = hand_over(&self.backlog, move || {
            queue.lock().unwrap().push_back(batch);
            napi::Status::Ok
        });
        assert_eq!(status, napi::Status::Ok);
    }

    fn room(&self, limit: usize) -> impl std::future::Future<Output = ()> + Send + '_ {
        self.backlog.room(limit)
    }
}

async fn until(what: &str, mut done: impl FnMut() -> bool) {
    tokio::time::timeout(Duration::from_secs(5), async {
        while !done() {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("timed out waiting for {what}"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stalled_js_loop_holds_the_backlog_at_its_limit_and_then_gets_every_event_in_order() {
    const CAPACITY: usize = 8;
    const MAX_BATCH: usize = 2;
    const EVENTS: u32 = 100;
    let limit = tsfn_backlog_limit(CAPACITY, MAX_BATCH);
    let backlog = TsfnBacklog::new();
    let taker = BacklogTaker(Arc::clone(&backlog));
    let queue = Arc::<Mutex<VecDeque<Vec<u32>>>>::default();
    let sink = StalledJs {
        backlog: Arc::clone(&backlog),
        queue: Arc::clone(&queue),
    };
    let tx = spawn_event_batcher(
        &tokio::runtime::Handle::current(),
        CAPACITY,
        MAX_BATCH,
        1,
        sink,
    );
    // Session events wait for a slot, so the producer waits too.
    let sent = Arc::new(AtomicUsize::new(0));
    let producer = tokio::spawn({
        let sent = Arc::clone(&sent);
        async move {
            for n in 0..EVENTS {
                tx.send(n).await.unwrap();
                sent.fetch_add(1, Ordering::SeqCst);
            }
        }
    });
    // At least: a batcher that ignored the limit would sail past it.
    until("the backlog to fill", || backlog.pending() >= limit).await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(backlog.pending(), limit, "a stalled loop gets no more");
    assert_eq!(queue.lock().unwrap().len(), limit);
    let held = sent.load(Ordering::SeqCst);
    assert!(
        held <= CAPACITY + (limit + 1) * MAX_BATCH,
        "the producer met the full channel after {held} events"
    );

    let mut received = Vec::new();
    let mut peak = 0;
    until("every event", || {
        peak = peak.max(backlog.pending());
        if let Some(batch) = queue.lock().unwrap().pop_front() {
            taker.0.taken();
            received.extend(batch);
        }
        received.len() == EVENTS as usize
    })
    .await;
    assert!(peak <= limit, "backlog peaked at {peak}");
    assert_eq!(received, (0..EVENTS).collect::<Vec<_>>());
    producer.await.unwrap();
}

/// The batch still being collected when the last sender goes is the final
/// one, and it waits for room like any other.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_final_batch_waits_for_room_in_a_full_backlog() {
    let backlog = TsfnBacklog::new();
    let taker = BacklogTaker(Arc::clone(&backlog));
    let queue = Arc::<Mutex<VecDeque<Vec<u32>>>>::default();
    // Full batches of two fill a backlog of two; the flush interval is far
    // away, so a fifth event is still being collected when the channel closes.
    let tx = spawn_event_batcher(
        &tokio::runtime::Handle::current(),
        4,
        2,
        10_000,
        StalledJs {
            backlog: Arc::clone(&backlog),
            queue: Arc::clone(&queue),
        },
    );
    for n in 0..4 {
        tx.try_send(n).unwrap();
    }
    until("the backlog to fill", || backlog.pending() == 2).await;
    tx.try_send(4).unwrap();
    drop(tx);
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(
        queue.lock().unwrap().len(),
        2,
        "the final batch went past a full backlog"
    );

    queue.lock().unwrap().pop_front();
    taker.0.taken();
    until("the final batch", || {
        queue.lock().unwrap().back() == Some(&vec![4])
    })
    .await;
}

/// Once napi finalizes the callback nothing will take the backlog, so the
/// batcher must not wait for it: it flushes and ends.
#[tokio::test]
async fn a_finalized_callback_never_holds_the_batcher() {
    let backlog = TsfnBacklog::new();
    let taker = BacklogTaker(Arc::clone(&backlog));
    let queue = Arc::<Mutex<VecDeque<Vec<u32>>>>::default();
    let tx = spawn_event_batcher(
        &tokio::runtime::Handle::current(),
        2,
        1,
        1,
        StalledJs {
            backlog: Arc::clone(&backlog),
            queue: Arc::clone(&queue),
        },
    );
    for n in 0..2 {
        tx.try_send(n).unwrap();
    }
    until("the backlog to fill", || backlog.pending() == 2).await;
    drop(taker);
    // More than the channel holds: a batcher still waiting would block these
    // sends, so they run apart and only the bounded wait below can fail.
    tokio::spawn(async move {
        for n in 2..6 {
            if tx.send(n).await.is_err() {
                return;
            }
        }
    });
    until("the batcher to flush", || queue.lock().unwrap().len() == 6).await;
}

#[test]
fn a_batch_napi_refuses_leaves_the_backlog() {
    let backlog = TsfnBacklog::new();
    assert_eq!(
        hand_over(&backlog, || napi::Status::Closing),
        napi::Status::Closing
    );
    assert_eq!(backlog.pending(), 0, "a refused batch is never taken");
    hand_over(&backlog, || napi::Status::Ok);
    assert_eq!(
        backlog.pending(),
        1,
        "an accepted batch waits for the JS side"
    );
}

#[tokio::test(start_paused = true)]
async fn a_stalled_js_loop_holds_the_backlog_at_its_limit_and_then_gets_every_event_in_order_safety()
 {
    let backlog = TsfnBacklog::new();
    let taker = BacklogTaker(Arc::clone(&backlog));
    let queue = Arc::<Mutex<VecDeque<Vec<u32>>>>::default();
    let tx = spawn_event_batcher(
        &tokio::runtime::Handle::current(),
        8,
        2,
        1,
        StalledJs {
            backlog: Arc::clone(&backlog),
            queue: Arc::clone(&queue),
        },
    );
    let limit = tsfn_backlog_limit(8, 2);
    // Four queued batches, one waiting for room, and eight channel slots.
    for n in 0..18 {
        tokio::time::timeout(Duration::from_secs(1), tx.send(n))
            .await
            .unwrap()
            .unwrap();
    }
    assert_eq!(backlog.pending(), limit);
    assert_eq!(queue.lock().unwrap().len(), limit);
    assert!(matches!(
        tx.try_send(18),
        Err(tokio::sync::mpsc::error::TrySendError::Full(18))
    ));
    drop(tx);

    let mut received = Vec::new();
    for _ in 0..64 {
        tokio::task::yield_now().await;
        assert!(backlog.pending() <= limit);
        if let Some(batch) = queue.lock().unwrap().pop_front() {
            assert_eq!(batch.len(), 2);
            taker.0.taken();
            received.extend(batch);
        }
        if Arc::strong_count(&queue) == 1 && queue.lock().unwrap().is_empty() {
            break;
        }
    }
    assert_eq!(Arc::strong_count(&queue), 1, "batcher released the sink");
    assert_eq!(backlog.pending(), 0);
    assert_eq!(received, (0..18).collect::<Vec<_>>());
}
