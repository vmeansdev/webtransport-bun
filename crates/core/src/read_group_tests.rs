use super::*;

fn data(len: usize) -> crate::error::WtResult<Option<FeedChunk>> {
    Ok(Some(FeedChunk::Batch(CoalescedChunks::for_tests(vec![
        7u8;
        len
    ]))))
}

fn drain(shared: &GroupShared) -> Vec<(u32, &'static str, usize)> {
    let mut queue = shared.queue.lock().unwrap();
    std::iter::from_fn(|| queue.pop_front())
        .map(|e| match e.payload {
            GroupPayload::Data(b) => (e.key, "data", b.len()),
            GroupPayload::End => (e.key, "end", 0),
            GroupPayload::Error(_) => (e.key, "error", 0),
        })
        .collect()
}

fn prepared(key: u32, credit: i64) -> Arc<GroupShared> {
    let shared = Arc::new(GroupShared::new());
    shared.prepare(key, credit).unwrap();
    shared
}

async fn bounded<T>(f: impl std::future::Future<Output = T>) -> T {
    tokio::time::timeout(std::time::Duration::from_secs(3), f)
        .await
        .expect("read group did not reach expected state")
}

async fn wait_for_queue(group: &GroupShared, expected: usize) {
    bounded(async {
        while group.queued() < expected {
            tokio::task::yield_now().await;
        }
    })
    .await;
    assert_eq!(group.queued(), expected);
}

#[tokio::test]
async fn feeder_delivers_batches_then_eof_in_order() {
    let shared = prepared(3, 1 << 20);
    let mut script = vec![data(10), data(20), Ok(None)].into_iter();
    let out = run_feeder(shared.clone(), 3, || {
        let next = script.next().unwrap();
        async move { next }
    })
    .await;
    assert!(out.is_ok());
    assert_eq!(
        drain(&shared),
        vec![(3, "data", 10), (3, "data", 20), (3, "end", 0)]
    );
    assert!(shared.credit(3).is_none(), "an ended feeder unregisters");
    assert_eq!(shared.live_keys(), 0);
    assert_eq!(shared.batched_entries.load(Ordering::Relaxed), 2);
}

#[tokio::test]
async fn feeder_forwards_the_error_code_and_stops() {
    let shared = prepared(1, 1 << 20);
    let mut calls = 0;
    run_feeder(shared.clone(), 1, || {
        calls += 1;
        async { Err(crate::error::WtError::exact("E_STREAM_RESET")) }
    })
    .await
    .unwrap();
    assert_eq!(calls, 1);
    let mut queue = shared.queue.lock().unwrap();
    match &queue.pop_front().unwrap().payload {
        GroupPayload::Error(error) => assert_eq!(error.to_string(), "E_STREAM_RESET"),
        _ => panic!("expected the error entry"),
    }
}

#[tokio::test]
async fn one_byte_of_credit_admits_exactly_one_read() {
    // The JS pump grants one byte per outstanding pull: each grant must
    // buy one read and nothing beyond it, whatever the chunk size.
    let shared = prepared(9, 1);
    let reads = Arc::new(AtomicU32::new(0));
    let r = reads.clone();
    let task = tokio::spawn(run_feeder(shared.clone(), 9, move || {
        r.fetch_add(1, Ordering::SeqCst);
        async { data(1400) }
    }));
    wait_for_queue(&shared, 1).await;
    assert_eq!(reads.load(Ordering::SeqCst), 1);
    // The pump tops the allowance back up to one byte: 1 - 1400 + 1400.
    let credit = shared.credit(9).unwrap();
    credit.available.fetch_add(1400, Ordering::AcqRel);
    credit.notify.notify_one();
    wait_for_queue(&shared, 2).await;
    assert_eq!(reads.load(Ordering::SeqCst), 2);
    tokio::task::yield_now().await;
    assert_eq!(reads.load(Ordering::SeqCst), 2, "no read without demand");
    shared.cancel(9);
    assert!(bounded(task).await.unwrap().is_ok());
    assert!(shared.credit(9).is_none());
}

#[tokio::test]
async fn an_empty_read_does_not_spend_the_demand() {
    let shared = prepared(4, 1);
    let mut script = vec![data(0), data(5)].into_iter();
    let reads = Arc::new(AtomicU32::new(0));
    let r = reads.clone();
    let task = tokio::spawn(run_feeder(shared.clone(), 4, move || {
        r.fetch_add(1, Ordering::SeqCst);
        let next = script.next().unwrap_or_else(|| data(1));
        async move { next }
    }));
    wait_for_queue(&shared, 2).await;
    assert_eq!(reads.load(Ordering::SeqCst), 2);
    shared.cancel(4);
    assert!(bounded(task).await.unwrap().is_ok());
}

#[tokio::test]
async fn closing_the_group_stops_feeders_and_drops_entries() {
    let shared = prepared(2, 10);
    let task = tokio::spawn(run_feeder(shared.clone(), 2, || async { data(10) }));
    wait_for_queue(&shared, 1).await;
    shared.close();
    assert!(bounded(task).await.unwrap().is_ok());
    shared.push(2, GroupPayload::End);
    assert!(drain(&shared).is_empty(), "a closed group queues nothing");
}

#[tokio::test]
async fn a_key_cannot_be_prepared_or_fed_twice_and_credit_must_be_positive() {
    let shared = prepared(5, 10);
    assert!(shared.prepare(5, 10).unwrap_err().contains("already live"));
    let Registration::Fed(_held) = shared.claim(5) else {
        panic!("first claim must feed");
    };
    let dup = run_feeder(shared.clone(), 5, || async { data(1) }).await;
    assert_eq!(
        dup.unwrap_err().to_string(),
        "E_INVALID_ARGUMENT: read group key already fed"
    );
    assert!(shared.prepare(6, 0).unwrap_err().contains("positive"));
}

#[tokio::test]
async fn a_cancel_before_the_feeder_starts_ends_it_unread() {
    let shared = prepared(4, 100);
    shared.cancel(4);
    assert_eq!(
        shared.live_keys(),
        0,
        "an unclaimed cancelled key is forgotten"
    );
    let mut reads = 0;
    let out = run_feeder(shared.clone(), 4, || {
        reads += 1;
        async { data(1) }
    })
    .await;
    assert!(out.is_ok());
    assert_eq!(reads, 0, "a pre-cancelled feeder reads nothing");
    assert!(drain(&shared).is_empty());
}

#[tokio::test]
async fn cancels_are_never_lost_however_many_feeders_are_pending() {
    // C-B3: thousands of start-then-cancel streams whose feeders have not
    // registered yet. Every one of them must end unread, and nothing may
    // be left behind once they have.
    let shared = Arc::new(GroupShared::new());
    let n = 5000u32;
    for key in 1..=n {
        shared.prepare(key, 1).unwrap();
        shared.cancel(key);
    }
    assert_eq!(shared.live_keys(), 0);
    let reads = Arc::new(AtomicU32::new(0));
    for key in 1..=n {
        let r = reads.clone();
        let out = run_feeder(shared.clone(), key, move || {
            r.fetch_add(1, Ordering::SeqCst);
            async { data(1) }
        })
        .await;
        assert!(out.is_ok());
    }
    assert_eq!(reads.load(Ordering::SeqCst), 0);
    assert_eq!(shared.live_keys(), 0);
}

#[tokio::test]
async fn late_cancels_of_finished_feeders_leave_nothing_behind() {
    let shared = Arc::new(GroupShared::new());
    for key in 0..5000 {
        shared.prepare(key, 1).unwrap();
        assert!(
            run_feeder(shared.clone(), key, || async { Ok(None) })
                .await
                .is_ok()
        );
        assert_eq!(shared.live_keys(), 0);
        shared.cancel(key);
    }
    assert_eq!(shared.live_keys(), 0);
}

#[tokio::test]
async fn a_cancel_after_the_feeder_ended_does_not_touch_a_reprepared_key() {
    let shared = prepared(8, 1);
    run_feeder(shared.clone(), 8, || async { Ok(None) })
        .await
        .unwrap();
    shared.cancel(8);
    shared.prepare(8, 1).unwrap();
    let Registration::Fed(credit) = shared.claim(8) else {
        panic!("a re-prepared key must feed");
    };
    assert!(!credit.cancelled.load(Ordering::Acquire));
}

fn budget() -> crate::client_stream::StreamBudget {
    crate::client_stream::StreamBudget {
        server_metrics: Arc::new(crate::server_metrics::ServerMetrics::default()),
        session_metrics: Arc::new(crate::session_registry::SessionMetrics::default()),
        stream_queued: Arc::new(AtomicU64::new(0)),
        max_global: 1 << 20,
        max_session: 1 << 18,
        max_stream: 1 << 16,
        capacity_notify: crate::client_stream::StreamBudget::new_notify(),
        direction: crate::client_stream::BudgetDirection::Receive,
        backpressure_timeout_ms: 1000,
        client_log: None,
    }
}

/// A batch (`CHUNK_BATCH` on) holding a real three-tier reservation.
fn reserved_batch(b: &crate::client_stream::StreamBudget, len: usize) -> FeedChunk {
    assert!(b.try_reserve(len as u64));
    FeedChunk::Batch(CoalescedChunks::from_chunks_for_tests(vec![
        crate::client_stream::StreamChunk::new(vec![1u8; len], Some(b.clone()), len as u64),
    ]))
}

fn reserved(b: &crate::client_stream::StreamBudget) -> (u64, u64, u64) {
    (
        b.server_metrics.queued_bytes_global.load(Ordering::Relaxed),
        b.session_metrics.queued_bytes.load(Ordering::Relaxed),
        b.stream_queued.load(Ordering::Relaxed),
    )
}

#[tokio::test]
async fn a_cancel_purges_queued_entries_and_returns_their_budget() {
    let b = budget();
    let shared = prepared(1, 1 << 20);
    shared.prepare(2, 1 << 20).unwrap();
    let Registration::Fed(c1) = shared.claim(1) else {
        panic!("claim 1")
    };
    let Registration::Fed(c2) = shared.claim(2) else {
        panic!("claim 2")
    };
    shared.push_fed(1, &c1, GroupPayload::Data(reserved_batch(&b, 300)));
    shared.push_fed(2, &c2, GroupPayload::Data(reserved_batch(&b, 50)));
    shared.push_fed(1, &c1, GroupPayload::Data(reserved_batch(&b, 200)));
    assert_eq!(reserved(&b), (550, 550, 550));
    shared.cancel(1);
    assert_eq!(reserved(&b), (50, 50, 50));
    // Key 1's entries are gone and their reservations returned; key 2's
    // entry is untouched.
    assert_eq!(drain(&shared), vec![(2, "data", 50)]);
    assert_eq!(reserved(&b), (0, 0, 0));
}

#[tokio::test]
async fn a_read_that_completes_after_the_cancel_is_dropped_with_its_budget() {
    // r2 A-B1: the pump may already have stopped (its last stream was
    // detached) when an in-flight read wins the race with the abort. The
    // entry must not land in a queue nothing drains.
    let b = budget();
    let shared = prepared(7, 1);
    let gate = Arc::new(Notify::new());
    let started = Arc::new(Notify::new());
    let signal = started.clone();
    let (g, bb) = (gate.clone(), b.clone());
    let task = tokio::spawn(run_feeder(shared.clone(), 7, move || {
        let (g, bb, signal) = (g.clone(), bb.clone(), signal.clone());
        async move {
            signal.notify_one();
            g.notified().await;
            Ok(Some(reserved_batch(&bb, 1400)))
        }
    }));
    bounded(started.notified()).await;
    shared.cancel(7);
    gate.notify_one();
    assert!(bounded(task).await.unwrap().is_ok());
    assert_eq!(shared.data_entries.load(Ordering::Relaxed), 1);
    assert_eq!(shared.queued(), 0);
    assert_eq!(shared.queued_bytes(), 0);
    assert_eq!(reserved(&b), (0, 0, 0));
    assert_eq!(shared.live_keys(), 0);
}

#[tokio::test]
async fn a_crossing_respects_its_byte_cap_and_releases_each_entry_as_taken() {
    // r4 C-B1: a crossing must not hold every drained entry (and its
    // reservation) while it copies them into JavaScript.
    let b = budget();
    let shared = Arc::new(GroupShared::new());
    let mut credits = Vec::new();
    for key in 1..=6u32 {
        shared.prepare(key, 1 << 20).unwrap();
        let Registration::Fed(c) = shared.claim(key) else {
            panic!("claim")
        };
        shared.push_fed(key, &c, GroupPayload::Data(reserved_batch(&b, 400)));
        credits.push(c);
    }
    shared.push_fed(1, &credits[0], GroupPayload::End);
    assert_eq!(reserved(&b).0, 2400);
    // A 1,000-byte cap: two 400-byte entries fit, the third would not.
    let mut taken = CrossingTally::default();
    let mut keys = Vec::new();
    while let Some(entry) = shared.take_for_crossing(&mut taken, 4096, 1000) {
        keys.push(entry.key);
        // "Copy into JS", then drop: the reservation goes with it, while
        // everything not yet taken stays reserved.
        drop(entry);
        assert_eq!(reserved(&b).0 as usize, shared.queued_bytes());
    }
    assert_eq!(keys, vec![1, 2]);
    assert_eq!(taken.bytes, 800);
    assert_eq!(reserved(&b).0, 1600);
    // The next crossing continues where this one stopped.
    let mut next = CrossingTally::default();
    let mut more = Vec::new();
    while let Some(entry) = shared.take_for_crossing(&mut next, 4096, 1000) {
        more.push(entry.key);
    }
    assert_eq!(more, vec![3, 4]);
    // The entry cap still applies, and a first entry larger than the
    // byte cap is still taken alone (a crossing always makes progress).
    let mut one = CrossingTally::default();
    assert_eq!(shared.take_for_crossing(&mut one, 1, 1000).unwrap().key, 5);
    assert!(shared.take_for_crossing(&mut one, 1, 1000).is_none());
    let mut tiny = CrossingTally::default();
    assert_eq!(
        shared.take_for_crossing(&mut tiny, 4096, 10).unwrap().key,
        6
    );
    // A terminal entry costs no bytes.
    assert_eq!(
        shared.take_for_crossing(&mut tiny, 4096, 10).unwrap().key,
        1
    );
    assert!(shared.take_for_crossing(&mut tiny, 4096, 10).is_none());
    assert_eq!(reserved(&b), (0, 0, 0));
}

#[tokio::test]
async fn data_and_batched_counts_are_kept_side_by_side() {
    let shared = prepared(8, 1 << 20);
    let mut script = vec![
        Ok(Some(FeedChunk::Single(vec![1u8; 3].into()))),
        data(4),
        Ok(None),
    ]
    .into_iter();
    run_feeder(shared.clone(), 8, || {
        let next = script.next().unwrap();
        async move { next }
    })
    .await
    .unwrap();
    assert_eq!(shared.data_entries.load(Ordering::Relaxed), 2);
    assert_eq!(shared.batched_entries.load(Ordering::Relaxed), 1);
}

#[tokio::test]
async fn a_push_before_next_parks_is_not_lost() {
    let shared = Arc::new(GroupShared::new());
    shared.push(1, GroupPayload::End);
    // The stored permit (or the non-empty check) must let this finish.
    tokio::time::timeout(std::time::Duration::from_secs(1), async {
        while !shared.has_ready() {
            shared.ready.notified().await;
        }
    })
    .await
    .expect("next would have hung");
}

#[derive(Default)]
struct ObservedWake(AtomicBool);

impl std::task::Wake for ObservedWake {
    fn wake(self: Arc<Self>) {
        self.0.store(true, Ordering::Release);
    }
}

impl ObservedWake {
    fn take(&self) -> bool {
        self.0.swap(false, Ordering::AcqRel)
    }
}

/// `next()`'s wait owns the group's shared state: a wait still parked when
/// its handle is finalized (a worker torn down with `next()` pending) wakes
/// on the group, where an `async fn(&self)` read the freed handle.
#[test]
fn a_pending_next_outlives_its_handle() {
    use std::future::Future;
    use std::task::{Context, Poll, Waker};

    let group = ReadGroup::new();
    let shared = lookup_group(group.id()).unwrap();
    let observed = Arc::new(ObservedWake::default());
    let waker = Waker::from(observed.clone());
    let mut cx = Context::from_waker(&waker);
    group.prepare(3, 1).unwrap();
    let mut next = Box::pin(group.wait_next(1));
    drop(group);
    assert!(next.as_mut().poll(&mut cx).is_pending());
    let credit = shared.credit(3).unwrap();
    shared.push_fed(3, &credit, GroupPayload::End);
    assert!(observed.take(), "the entry wakes the orphaned wait");
    assert!(matches!(next.as_mut().poll(&mut cx), Poll::Ready(Some(_))));

    let mut closed = Box::pin(next_after_close());
    assert!(matches!(closed.as_mut().poll(&mut cx), Poll::Ready(None)));
}

fn next_after_close() -> impl std::future::Future<Output = Option<ReadyBatch>> {
    let group = ReadGroup::new();
    let wait = group.wait_next(1);
    group.close();
    wait
}

#[test]
fn accepted_feeder_entry_wakes_a_waiting_consumer() {
    use std::future::Future;
    use std::task::{Context, Poll, Waker};

    let group = ReadGroup::new();
    let shared = lookup_group(group.id()).unwrap();
    let observed = Arc::new(ObservedWake::default());
    let waker = Waker::from(observed.clone());
    let mut cx = Context::from_waker(&waker);
    let mut next = std::pin::pin!(group.wait_next(1));
    assert!(next.as_mut().poll(&mut cx).is_pending());

    group.prepare(7, 1).unwrap();
    let credit = shared.credit(7).unwrap();
    shared.push_fed(7, &credit, GroupPayload::End);
    assert!(observed.take(), "accepted entry must wake the parked next");
    assert!(matches!(next.as_mut().poll(&mut cx), Poll::Ready(Some(_))));
    assert_eq!(drain(&shared), vec![(7, "end", 0)]);

    // A late completion after cancellation must neither queue nor wake.
    group.cancel(7);
    let mut waiting = std::pin::pin!(group.wait_next(1));
    assert!(waiting.as_mut().poll(&mut cx).is_pending());
    shared.push_fed(7, &credit, GroupPayload::End);
    assert!(!observed.take(), "rejected entry must not wake next");
    assert!(drain(&shared).is_empty());
}

#[test]
fn feeder_reads_only_with_positive_credit_and_wakes_on_grant_or_cancel() {
    use std::cell::Cell;
    use std::future::{Future, ready};
    use std::task::{Context, Poll, Waker};

    let group = ReadGroup::new();
    group.prepare(9, 1).unwrap();
    let shared = lookup_group(group.id()).unwrap();
    let credit = shared.credit(9).unwrap();
    let reads = Cell::new(0);
    let mut feeder = std::pin::pin!(run_feeder(shared.clone(), 9, || {
        reads.set(reads.get() + 1);
        assert!(reads.get() <= 2, "read exceeded the two one-byte grants");
        ready(data(1))
    }));
    let observed = Arc::new(ObservedWake::default());
    let waker = Waker::from(observed.clone());
    let mut cx = Context::from_waker(&waker);
    assert!(feeder.as_mut().poll(&mut cx).is_pending());
    assert_eq!(
        reads.get(),
        1,
        "initial positive credit must admit exactly one read"
    );
    assert_eq!(credit.available.load(Ordering::Acquire), 0);
    assert_eq!(drain(&shared), vec![(9, "data", 1)]);
    assert!(!observed.take(), "a parked feeder must not wake itself");
    assert!(feeder.as_mut().poll(&mut cx).is_pending());
    assert_eq!(reads.get(), 1, "zero credit must prevent another read");

    group.grant(9, 1);
    assert!(observed.take(), "grant must wake the parked feeder");
    assert_eq!(credit.available.load(Ordering::Acquire), 1);
    assert!(feeder.as_mut().poll(&mut cx).is_pending());
    assert_eq!(reads.get(), 2, "restored credit must resume reading");
    assert_eq!(credit.available.load(Ordering::Acquire), 0);
    assert_eq!(shared.queued_bytes(), 1);
    assert!(!observed.take());

    group.cancel(9);
    assert!(observed.take(), "cancel must wake the parked feeder");
    assert!(matches!(feeder.as_mut().poll(&mut cx), Poll::Ready(Ok(()))));
    assert_eq!(reads.get(), 2, "cancellation must end the feeder unread");
    assert_eq!(group.live_keys(), 0);
    assert!(
        drain(&shared).is_empty(),
        "cancel must purge the queued byte"
    );
}

#[test]
fn a_purge_keeps_both_the_purged_and_the_kept_entries_in_queue_order() {
    let mut queue = GroupQueue::default();
    let tagged = [
        (2, "a"),
        (1, "b"),
        (3, "c"),
        (1, "d"),
        (2, "e"),
        (4, "f"),
        (1, "g"),
    ];
    for (key, tag) in tagged {
        queue.push_back(GroupEntry {
            key,
            payload: GroupPayload::Error(crate::error::WtError::exact(tag)),
        });
    }
    let tags = |entries: &mut dyn Iterator<Item = &GroupEntry>| -> Vec<String> {
        entries
            .map(|e| match &e.payload {
                GroupPayload::Error(tag) => tag.to_string(),
                _ => unreachable!("every entry is tagged"),
            })
            .collect()
    };
    let purged = queue.purge(1);
    assert_eq!(tags(&mut purged.iter()), ["b", "d", "g"]);
    assert_eq!(
        tags(&mut queue.iter()),
        ["a", "c", "e", "f"],
        "the kept entries must stay in queue order"
    );
    assert_eq!(queue.counts(), HashMap::from([(2, 2), (3, 1), (4, 1)]));
}

#[test]
fn the_queue_counts_entries_per_key_and_purges_only_a_key_that_has_some() {
    let mut queue = GroupQueue::default();
    for key in [1, 2, 1, 3] {
        queue.push_back(GroupEntry {
            key,
            payload: GroupPayload::End,
        });
    }
    assert_eq!(queue.counts(), HashMap::from([(1, 2), (2, 1), (3, 1)]));
    // A key with nothing queued leaves the queue alone.
    assert!(queue.purge(9).is_empty());
    assert_eq!(queue.len(), 4);
    let purged = queue.purge(1);
    assert_eq!(purged.iter().map(|e| e.key).collect::<Vec<_>>(), [1, 1]);
    assert_eq!(queue.iter().map(|e| e.key).collect::<Vec<_>>(), [2, 3]);
    assert_eq!(queue.counts(), HashMap::from([(2, 1), (3, 1)]));
    // Popping a key's last entry forgets the key, so the map stays bounded.
    assert_eq!(queue.pop_front().map(|e| e.key), Some(2));
    assert_eq!(queue.counts(), HashMap::from([(3, 1)]));
    queue.clear();
    assert!(queue.counts().is_empty() && queue.is_empty());
}
