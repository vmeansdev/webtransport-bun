use super::*;
use crate::stream_fault::{DiscardFault, StreamFault};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use tokio::sync::Notify;

/// Test double for the session-owned discard state.
#[derive(Default)]
struct FakeDiscardSink {
    completed: AtomicU64,
    errors: std::sync::Mutex<Vec<DiscardFault>>,
    polls: std::sync::Mutex<Vec<Instant>>,
    closed: AtomicBool,
}

impl StreamDiscardSink for FakeDiscardSink {
    fn record(&self, result: std::result::Result<(), DiscardFault>) {
        match result {
            Ok(()) => {
                self.completed.fetch_add(1, Ordering::AcqRel);
            }
            Err(error) => {
                self.errors.lock().unwrap().push(error);
            }
        }
    }

    fn completed(&self) -> u64 {
        self.completed.load(Ordering::Acquire)
    }

    fn failures(&self) -> (u64, Option<DiscardFault>) {
        let errors = self.errors.lock().unwrap();
        (errors.len() as u64, errors.first().cloned())
    }

    fn is_closed(&self) -> bool {
        self.polls.lock().unwrap().push(Instant::now());
        self.closed.load(Ordering::Acquire)
    }
}

const CLOSED: DiscardFault = DiscardFault::Stream(StreamFault::Code("E_SESSION_CLOSED"));
const RESET: DiscardFault = DiscardFault::Stream(StreamFault::Code("E_STREAM_RESET"));

struct FakeDiscardStream(std::result::Result<(), DiscardFault>);

impl DiscardableStream for FakeDiscardStream {
    fn discard_stream(
        &mut self,
        _scratch: &mut [u8],
    ) -> impl std::future::Future<Output = std::result::Result<(), DiscardFault>> + Send {
        let result = self.0;
        async move { result }
    }
}

fn queued_streams(
    results: Vec<std::result::Result<(), DiscardFault>>,
) -> tokio::sync::mpsc::Receiver<Box<FakeDiscardStream>> {
    let (tx, rx) = tokio::sync::mpsc::channel(results.len().max(1));
    for result in results {
        tx.try_send(Box::new(FakeDiscardStream(result)))
            .expect("queue capacity");
    }
    rx
}

#[tokio::test(flavor = "current_thread")]
async fn queued_discard_preserves_completed_count_when_a_stream_errors() {
    let sink = FakeDiscardSink::default();
    let mut rx = queued_streams(vec![Ok(()), Ok(()), Err(CLOSED), Ok(())]);
    let mut outcome = StreamDiscardOutcome::default();
    let deadline = Some(Instant::now() + Duration::from_millis(500));
    let keep_waiting = drain_queued_discard_streams(&mut rx, &sink, deadline, &mut outcome).await;

    assert!(!keep_waiting, "a session-closed race ends the drain");
    assert_eq!(sink.completed(), 2);
    assert_eq!(outcome.errored, 1);
    assert!(!outcome.timed_out);
    assert_eq!(outcome.first_failure, Some(CLOSED));

    outcome.completed = sink.completed();
    assert_eq!(
        finish_stream_discard(crate::client_stream::StreamKind::Bidi, outcome),
        Some(2)
    );
}

#[tokio::test(flavor = "current_thread")]
async fn close_race_does_not_mark_the_drain_failed() {
    let outcome = StreamDiscardOutcome {
        completed: 7,
        errored: 1,
        timed_out: false,
        first_failure: Some(CLOSED),
    };
    assert_eq!(
        finish_stream_discard(crate::client_stream::StreamKind::Uni, outcome),
        Some(7)
    );

    // A reset race is non-terminal: it is diagnostic only and must not
    // shrink or replace the delivered count.
    let sink = FakeDiscardSink::default();
    let mut rx = queued_streams(vec![Err(RESET), Ok(()), Ok(())]);
    let mut outcome = StreamDiscardOutcome::default();
    let deadline = Some(Instant::now() + Duration::from_millis(500));
    drain_queued_discard_streams(&mut rx, &sink, deadline, &mut outcome).await;
    assert_eq!(sink.completed(), 2, "drain continues past a reset");
    assert_eq!(outcome.errored, 1);
    assert_eq!(outcome.first_failure, Some(RESET));
}

#[tokio::test(flavor = "current_thread")]
async fn queued_drain_keeps_the_first_diagnostic_and_counts_every_error() {
    let sink = FakeDiscardSink::default();
    let mut rx = queued_streams(vec![
        Err(DiscardFault::Stream(StreamFault::PeerReset(1))),
        Err(DiscardFault::Stream(StreamFault::PeerReset(2))),
        Ok(()),
    ]);
    let mut outcome = StreamDiscardOutcome::default();
    drain_queued_discard_streams(
        &mut rx,
        &sink,
        Some(Instant::now() + Duration::from_millis(500)),
        &mut outcome,
    )
    .await;

    assert_eq!(outcome.errored, 2, "every failure is counted");
    assert_eq!(
        outcome.first_failure,
        Some(DiscardFault::Stream(StreamFault::PeerReset(1))),
        "the first error is kept, not the last"
    );
    assert_eq!(outcome.completed, 0, "the wait phase owns the count");
    assert_eq!(sink.completed(), 1);
}

#[tokio::test(start_paused = true)]
async fn queued_drain_without_a_deadline_stops_when_the_queue_goes_idle() {
    let (tx, mut rx) = tokio::sync::mpsc::channel::<Box<FakeDiscardStream>>(1);
    tx.try_send(Box::new(FakeDiscardStream(Ok(())))).unwrap();
    let sink = FakeDiscardSink::default();
    let mut outcome = StreamDiscardOutcome::default();

    assert_eq!(STREAM_DISCARD_QUEUE_IDLE, Duration::from_millis(100));
    let started = tokio::time::Instant::now();
    let keep_waiting = tokio::time::timeout(
        Duration::from_secs(1),
        drain_queued_discard_streams(&mut rx, &sink, None, &mut outcome),
    )
    .await
    .expect("idle queue must yield");
    let elapsed = started.elapsed();

    // The sender is still open: the loop must end on the idle window, not
    // on channel close, and must not be treated as a timeout.
    assert!(keep_waiting, "an idle queue hands off to the wait phase");
    assert!(!outcome.timed_out);
    assert_eq!(sink.completed(), 1);
    assert_eq!(elapsed, Duration::from_millis(100));
    drop(tx);
}

#[tokio::test(flavor = "current_thread")]
async fn queued_drain_reports_an_expired_deadline_without_touching_the_queue() {
    let sink = FakeDiscardSink::default();
    let mut rx = queued_streams(vec![Ok(())]);
    let mut outcome = StreamDiscardOutcome::default();

    let keep_waiting = drain_queued_discard_streams(
        &mut rx,
        &sink,
        Some(Instant::now() - Duration::from_millis(1)),
        &mut outcome,
    )
    .await;

    assert!(!keep_waiting);
    assert!(outcome.timed_out);
    assert_eq!(sink.completed(), 0, "an expired deadline consumes nothing");
    assert!(
        rx.try_recv().is_ok(),
        "expired drain removed a queued handle"
    );
}

#[tokio::test(start_paused = true)]
async fn wait_phase_without_a_deadline_returns_once_the_session_closes() {
    let sink = FakeDiscardSink::default();
    let mut outcome = StreamDiscardOutcome::default();
    let start = Instant::now();
    tokio::time::timeout(Duration::from_secs(1), async {
        tokio::join!(wait_for_stream_discard(&sink, None, &mut outcome), async {
            tokio::time::sleep(Duration::from_millis(20)).await;
            sink.record(Ok(()));
            sink.closed.store(true, Ordering::Release);
        });
    })
    .await
    .expect("session closure must unpark discard");
    assert!(
        start.elapsed() <= Duration::from_millis(50),
        "no-deadline poll exceeded 50ms"
    );
    assert_eq!(outcome.completed, 1);
    assert!(!outcome.timed_out, "a close is not a deadline expiry");
}

#[tokio::test(flavor = "current_thread")]
async fn unexpected_discard_errors_are_reported_but_never_shrink_the_count() {
    if std::env::var_os("WT_TEST_DIAGNOSTIC_CHILD").is_none() {
        let stderr = crate::test_support::diagnostic_child(false);
        assert!(stderr.contains(
            "bidi discard completed 4 stream(s) with 1 error(s); first: E_INTERNAL: deferred stream lock poisoned"
        ));
        assert!(!stderr.contains("uni discard"));
        return;
    }
    let expected = StreamDiscardOutcome {
        completed: 2,
        errored: 1,
        timed_out: false,
        first_failure: Some(RESET),
    };
    assert_eq!(
        finish_stream_discard(crate::client_stream::StreamKind::Uni, expected),
        Some(2)
    );
    let outcome = StreamDiscardOutcome {
        completed: 4,
        errored: 1,
        timed_out: false,
        first_failure: Some(DiscardFault::DeferredLockPoisoned),
    };
    assert_eq!(
        finish_stream_discard(crate::client_stream::StreamKind::Bidi, outcome),
        Some(4)
    );
}

#[tokio::test(flavor = "current_thread")]
async fn discard_streams_drains_the_queue_then_reports_the_session_count() {
    let sink = FakeDiscardSink::default();
    sink.closed.store(true, Ordering::Release);
    let rx = Arc::new(tokio::sync::Mutex::new(queued_streams(vec![
        Ok(()),
        Ok(()),
    ])));

    let count = discard_streams_for_session(
        crate::client_stream::StreamKind::Bidi,
        rx,
        sink,
        Some(Instant::now() + Duration::from_millis(500)),
    )
    .await;

    assert_eq!(count, Some(2));
}

#[tokio::test(start_paused = true)]
async fn discard_streams_reports_the_count_when_a_close_race_ends_the_drain() {
    let sink = FakeDiscardSink::default();
    let rx = Arc::new(tokio::sync::Mutex::new(queued_streams(vec![
        Ok(()),
        Err(CLOSED),
        Ok(()),
    ])));

    let started = Instant::now();
    let count = tokio::time::timeout(
        Duration::from_secs(6),
        discard_streams_for_session(
            crate::client_stream::StreamKind::Uni,
            rx,
            sink,
            Some(started + Duration::from_secs(5)),
        ),
    )
    .await
    .expect("bounded close-race drain");
    assert_eq!(count, Some(1), "the close race keeps what was delivered");
    assert_eq!(
        started.elapsed(),
        Duration::ZERO,
        "a terminal error must skip the wait phase"
    );
}

#[tokio::test(start_paused = true)]
async fn discard_streams_is_bounded_by_a_parked_accept_pull() {
    let rx = Arc::new(tokio::sync::Mutex::new(queued_streams(vec![Ok(())])));
    let held = Arc::clone(&rx);
    let guard = held.lock().await;
    let sink = FakeDiscardSink::default();
    sink.record(Ok(()));

    sink.record(Ok(()));
    let started = Instant::now();
    let count = tokio::time::timeout(
        Duration::from_secs(1),
        discard_streams_for_session(
            crate::client_stream::StreamKind::Bidi,
            rx,
            sink,
            Some(started + Duration::from_millis(40)),
        ),
    )
    .await
    .expect("bounded parked accept");
    assert_eq!(
        count,
        Some(2),
        "a held queue still reports what the accept loop consumed"
    );
    assert_eq!(
        started.elapsed(),
        Duration::from_millis(40),
        "parked accept deadline changed"
    );
    assert_eq!(guard.len(), 1);
    drop(guard);
}

#[tokio::test(flavor = "current_thread")]
async fn native_helpers_are_null_for_an_unknown_session() {
    assert_eq!(
        discard_bidi_streams_for_session(
            crate::session_registry::for_tests(),
            "missing-discard",
            None
        )
        .await
        .unwrap(),
        None
    );
    assert_eq!(
        discard_uni_streams_for_session(
            crate::session_registry::for_tests(),
            "missing-discard",
            Some(Duration::from_millis(10))
        )
        .await
        .unwrap(),
        None
    );
    assert_eq!(
        discard_datagram_for_session(
            crate::session_registry::for_tests(),
            "missing-discard",
            None
        )
        .await
        .unwrap(),
        None
    );
    assert_eq!(
        discard_datagrams_for_session(
            crate::session_registry::for_tests(),
            "missing-discard",
            None
        )
        .await
        .unwrap(),
        None
    );
}

#[tokio::test(start_paused = true)]
async fn wait_phase_reports_completed_count_on_deadline() {
    let started = Instant::now();
    let sink = FakeDiscardSink::default();
    sink.record(Ok(()));
    sink.record(Err(RESET));
    let mut outcome = StreamDiscardOutcome::default();
    tokio::time::timeout(
        Duration::from_secs(1),
        wait_for_stream_discard(
            &sink,
            Some(started + Duration::from_millis(60)),
            &mut outcome,
        ),
    )
    .await
    .expect("bounded direct wait");
    let polls = sink.polls.lock().unwrap().clone();
    assert_eq!(polls.first(), Some(&started));
    assert_eq!(polls.last(), Some(&(started + Duration::from_millis(60))));
    assert!(
        polls
            .windows(2)
            .all(|p| p[1] - p[0] <= Duration::from_millis(50)),
        "direct wait exceeded 50ms poll limit"
    );
    assert_eq!(started.elapsed(), Duration::from_millis(60));
    assert_eq!(
        outcome.errored, 1,
        "the native wait includes the direct error count"
    );
    assert_eq!(outcome.completed, 1);
    assert!(outcome.timed_out);
    assert_eq!(outcome.first_failure, Some(RESET));
    assert_eq!(
        finish_stream_discard(crate::client_stream::StreamKind::Bidi, outcome),
        Some(1)
    );
}

#[tokio::test(flavor = "current_thread")]
async fn wait_phase_returns_count_when_session_closes() {
    let sink = FakeDiscardSink::default();
    sink.record(Ok(()));
    sink.closed.store(true, Ordering::Release);
    let mut outcome = StreamDiscardOutcome::default();
    tokio::time::timeout(
        Duration::from_secs(1),
        wait_for_stream_discard(&sink, None, &mut outcome),
    )
    .await
    .expect("already closed discard must not park");
    assert_eq!(outcome.completed, 1);
    assert!(!outcome.timed_out);
}

#[tokio::test(start_paused = true)]
async fn discard_deadline_bounds_the_accept_lock_phase() {
    let lock = Arc::new(tokio::sync::Mutex::new(0u8));
    let held = Arc::clone(&lock);
    let guard = held.lock_owned().await;
    let started = Instant::now();
    let acquired = tokio::time::timeout(
        Duration::from_secs(1),
        lock_with_deadline(&lock, Some(started + Duration::from_millis(40))),
    )
    .await
    .expect("bounded accept lock");
    assert!(acquired.is_none(), "held lock must not be acquired");
    assert_eq!(
        started.elapsed(),
        Duration::from_millis(40),
        "accept lock deadline changed"
    );
    drop(guard);
    assert!(
        tokio::time::timeout(Duration::from_secs(1), lock_with_deadline(&lock, None))
            .await
            .unwrap()
            .is_some()
    );
    for deadline in [Some(Instant::now() + Duration::from_millis(40)), None] {
        let held = lock.try_lock().unwrap();
        let start = Instant::now();
        let (got, ()) = tokio::time::timeout(Duration::from_secs(1), async {
            tokio::join!(lock_with_deadline(&lock, deadline), async move {
                tokio::time::sleep(Duration::from_millis(19)).await;
                drop(held);
            })
        })
        .await
        .expect("bounded wake on release");
        assert!(got.is_some(), "released queue must be acquired");
        assert_eq!(start.elapsed(), Duration::from_millis(19));
    }
}

#[tokio::test(start_paused = true)]
async fn direct_closure_precedes_deadline_at_same_instant() {
    let sink = FakeDiscardSink::default();
    sink.record(Ok(()));
    sink.closed.store(true, Ordering::Release);
    let mut outcome = StreamDiscardOutcome::default();
    tokio::time::timeout(
        Duration::from_secs(1),
        wait_for_stream_discard(&sink, Some(Instant::now()), &mut outcome),
    )
    .await
    .expect("bounded simultaneous close");
    assert!(
        !outcome.timed_out,
        "direct closure outranks simultaneous expiry"
    );
    assert_eq!(outcome.completed, 1);
}

#[test]
fn discard_error_classification_separates_terminal_and_expected() {
    let peer_reset = DiscardFault::Stream(StreamFault::PeerReset(7));
    assert!(CLOSED.ends_session(), "a close ends_session");
    assert!(!RESET.ends_session(), "a reset never ends_session");
    assert!(
        !peer_reset.ends_session(),
        "a peer reset never ends_session"
    );
    assert!(RESET.is_expected());
    assert!(peer_reset.is_expected());
    assert!(!DiscardFault::DeferredLockPoisoned.is_expected());
    let internal = DiscardFault::Stream(StreamFault::Code("E_INTERNAL"));
    assert!(
        !internal.ends_session(),
        "an internal fault never ends_session"
    );
    assert!(!internal.is_expected(), "an internal fault is not expected");
    assert_eq!(CLOSED.diagnostic(), "E_SESSION_CLOSED");
    assert_eq!(peer_reset.diagnostic(), "E_STREAM_RESET");
    assert_eq!(
        DiscardFault::DeferredLockPoisoned.diagnostic(),
        "E_INTERNAL: deferred stream lock poisoned"
    );
}

#[test]
fn empty_discard_still_reports_nothing() {
    assert_eq!(
        finish_stream_discard(
            crate::client_stream::StreamKind::Bidi,
            StreamDiscardOutcome::default()
        ),
        None
    );
}

#[test]
fn session_metrics_snapshot_from_reads_atomics() {
    let sm = SessionMetrics::default();
    sm.datagrams_in.store(17, Ordering::Relaxed);
    sm.datagrams_out.store(5, Ordering::Relaxed);
    sm.streams_bidi_active.store(2, Ordering::Relaxed);
    sm.streams_uni_active.store(1, Ordering::Relaxed);
    sm.queued_bytes.store(99, Ordering::Relaxed);
    sm.queued_bytes_send.store(7, Ordering::Relaxed);
    sm.stream_write_wait_count.store(12, Ordering::Relaxed);
    sm.stream_write_timeout_count.store(4, Ordering::Relaxed);
    sm.streams_abandoned.store(11, Ordering::Relaxed);
    let snap = session_metrics_snapshot_from(Some(&sm));
    assert_eq!(snap.datagrams_in, 17);
    assert_eq!(snap.datagrams_out, 5);
    assert_eq!(snap.streams_active, 3);
    assert_eq!(snap.queued_bytes, 106);
    assert_eq!(snap.stream_write_wait_count, 12);
    assert_eq!(snap.stream_write_timeout_count, 4);
    assert_eq!(snap.streams_abandoned, 11);
    let empty = session_metrics_snapshot_from(None);
    assert_eq!(empty.streams_active, 0);
}

#[test]
fn handle_metrics_keep_the_retained_block_once_the_registry_entry_is_gone() {
    let retained = Arc::new(SessionMetrics::default());
    retained.datagrams_out.store(3, Ordering::Relaxed);
    retained.datagrams_in.store(2, Ordering::Relaxed);
    let snap = session_metrics_for_handle(
        crate::session_registry::for_tests(),
        Some(&retained),
        "closed-and-removed",
    );
    assert_eq!(snap.datagrams_out, 3);
    assert_eq!(snap.datagrams_in, 2);

    let unresolved = session_metrics_for_handle(
        crate::session_registry::for_tests(),
        None,
        "closed-and-removed",
    );
    assert_eq!(unresolved.datagrams_out, 0);
}

#[test]
fn stream_kind_has_capacity_respects_global_and_per_kind_caps() {
    let sm = SessionMetrics::default();
    assert!(stream_kind_has_capacity(
        crate::client_stream::StreamKind::Bidi,
        0,
        10,
        &sm,
        2,
        2
    ));
    assert!(stream_kind_has_capacity(
        crate::client_stream::StreamKind::Uni,
        0,
        10,
        &sm,
        2,
        2
    ));

    sm.streams_bidi_active.store(2, Ordering::Relaxed);
    assert!(
        !stream_kind_has_capacity(crate::client_stream::StreamKind::Bidi, 2, 10, &sm, 2, 3),
        "bidi cap uses its own limit"
    );
    assert!(stream_kind_has_capacity(
        crate::client_stream::StreamKind::Uni,
        2,
        10,
        &sm,
        2,
        3
    ));
    sm.streams_uni_active.store(2, Ordering::Relaxed);
    assert!(
        stream_kind_has_capacity(crate::client_stream::StreamKind::Uni, 4, 10, &sm, 2, 3),
        "third uni slot still available"
    );
    sm.streams_bidi_active.store(1, Ordering::Relaxed);
    sm.streams_uni_active.store(3, Ordering::Relaxed);
    assert!(!stream_kind_has_capacity(
        crate::client_stream::StreamKind::Uni,
        4,
        10,
        &sm,
        2,
        3
    ));
    assert!(stream_kind_has_capacity(
        crate::client_stream::StreamKind::Bidi,
        4,
        10,
        &sm,
        2,
        3
    ));

    // Global cap blocks even when per-kind still has room.
    sm.streams_bidi_active.store(0, Ordering::Relaxed);
    sm.streams_uni_active.store(0, Ordering::Relaxed);
    assert!(!stream_kind_has_capacity(
        crate::client_stream::StreamKind::Bidi,
        10,
        10,
        &sm,
        2,
        2
    ));
    assert!(stream_kind_has_capacity(
        crate::client_stream::StreamKind::Bidi,
        9,
        10,
        &sm,
        2,
        2
    ));
    assert!(!stream_kind_has_capacity(
        crate::client_stream::StreamKind::Uni,
        10,
        10,
        &sm,
        2,
        3
    ));
    assert!(stream_kind_has_capacity(
        crate::client_stream::StreamKind::Uni,
        9,
        10,
        &sm,
        2,
        3
    ));
}

#[tokio::test(start_paused = true)]
async fn wait_capacity_with_timeout_unknown_session_is_closed() {
    let start = Instant::now();
    let err = tokio::time::timeout(
        Duration::from_secs(1),
        wait_session_stream_capacity(
            crate::session_registry::for_tests(),
            "no-such-session".into(),
            30,
            crate::client_stream::StreamKind::Bidi,
        ),
    )
    .await
    .expect("bounded missing session")
    .unwrap_err();
    assert_eq!(err.to_string(), "E_SESSION_CLOSED");
    assert_eq!(start.elapsed(), Duration::ZERO);
}

#[tokio::test(start_paused = true)]
async fn wait_capacity_returns_closed_when_snapshot_missing() {
    let start = Instant::now();
    let err = tokio::time::timeout(
        Duration::from_secs(1),
        wait_stream_kind_capacity_with_timeout(
            50,
            crate::client_stream::StreamKind::Bidi,
            &mut || None,
        ),
    )
    .await
    .expect("bounded missing session")
    .unwrap_err();
    assert_eq!(err.to_string(), "E_SESSION_CLOSED");
    assert_eq!(start.elapsed(), Duration::ZERO);
}

#[tokio::test(start_paused = true)]
async fn wait_capacity_succeeds_when_already_under_cap() {
    let start = Instant::now();
    let notify = Arc::new(Notify::new());
    tokio::time::timeout(
        Duration::from_secs(1),
        wait_stream_kind_capacity_with_timeout(
            50,
            crate::client_stream::StreamKind::Bidi,
            &mut || {
                Some(StreamCapacityView {
                    global_active: 0,
                    max_global: 10,
                    bidi_active: 0,
                    uni_active: 0,
                    max_bidi: 2,
                    max_uni: 2,
                    global_notify: Arc::new(Notify::new()),
                    notify: Arc::clone(&notify),
                })
            },
        ),
    )
    .await
    .expect("bounded capacity wait")
    .expect("under cap must succeed immediately");
    assert_eq!(start.elapsed(), Duration::ZERO);
}

#[tokio::test(start_paused = true)]
async fn wait_capacity_times_out_when_cap_never_frees() {
    let start = Instant::now();
    let notify = Arc::new(Notify::new());
    let err = tokio::time::timeout(
        Duration::from_secs(1),
        wait_stream_kind_capacity_with_timeout(
            20,
            crate::client_stream::StreamKind::Uni,
            &mut || {
                Some(StreamCapacityView {
                    global_active: 2,
                    max_global: 10,
                    bidi_active: 0,
                    uni_active: 2,
                    max_bidi: 2,
                    max_uni: 2,
                    global_notify: Arc::new(Notify::new()),
                    notify: Arc::clone(&notify),
                })
            },
        ),
    )
    .await
    .expect("bounded capacity wait")
    .unwrap_err();
    assert_eq!(
        err.to_string(),
        "E_BACKPRESSURE_TIMEOUT",
        "exact stream timeout code"
    );
    assert_eq!(
        start.elapsed(),
        Duration::from_millis(20),
        "stream wait deadline shifted"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn wait_capacity_wakes_when_notify_fires() {
    let notify = Arc::new(Notify::new());
    use std::future::{Future, poll_fn};
    use std::task::Poll;
    let full = AtomicBool::new(true);
    let mut load = || {
        Some(StreamCapacityView {
            global_active: 1,
            max_global: 10,
            bidi_active: u64::from(full.load(Ordering::Acquire)),
            uni_active: 0,
            max_bidi: 1,
            max_uni: 2,
            global_notify: Arc::new(Notify::new()),
            notify: Arc::clone(&notify),
        })
    };
    let mut waiter = std::pin::pin!(wait_stream_kind_capacity_with_timeout(
        500,
        crate::client_stream::StreamKind::Bidi,
        &mut load
    ));
    poll_fn(|cx| {
        assert!(waiter.as_mut().poll(cx).is_pending());
        Poll::Ready(())
    })
    .await;
    full.store(false, Ordering::Release);
    notify.notify_waiters();
    tokio::time::timeout(Duration::from_millis(250), waiter)
        .await
        .expect("capacity should wake before the deadline")
        .expect("notify must unblock capacity wait");
}

struct LoopbackSession {
    id: String,
    conn: wtransport::Connection,
    metrics: Arc<crate::server_metrics::ServerMetrics>,
    _endpoint: wtransport::Endpoint<wtransport::endpoint::endpoint_side::Client>,
    _shutdown: crate::server_spawn::ShutdownOnDrop,
}

#[path = "session/registry_lifecycle_tests.rs"]
mod registry_lifecycle;

/// A batch's place charged with its payload, as the binding takes it.
fn admitted_batch(
    id: &str,
    prepared: &crate::datagram_batch::PreparedBatch,
) -> Option<session_registry::SendLinePlace> {
    let charge = crate::datagram_batch::batch_charge(prepared.items.iter().map(Vec::len));
    begin_datagram_batch(crate::session_registry::for_tests(), id, charge).expect("batch admitted")
}

fn unique_registry_owner() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(0xc105_ed00);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

/// Start a loopback server, connect a real client, and return the accepted
/// server-side session. Callers drive real QUIC streams through it.
async fn start_loopback_session(server_id: u64) -> LoopbackSession {
    start_loopback_session_with(server_id, &crate::limits::Limits::default()).await
}

async fn start_loopback_session_with(
    server_id: u64,
    limits: &crate::limits::Limits,
) -> LoopbackSession {
    use crate::SessionEvent;
    use crate::client::insecure_loopback_client_config;

    let (session_tx, mut session_rx) = tokio::sync::mpsc::channel(8);
    let (metrics, shutdown, port) = start_loopback_server(server_id, limits, session_tx);
    let client_cfg = insecure_loopback_client_config().expect("client cfg");
    let endpoint = wtransport::Endpoint::client(client_cfg).expect("client endpoint");
    let conn = endpoint
        .connect(format!("https://127.0.0.1:{port}/"))
        .await
        .expect("connect");
    let event = tokio::time::timeout(Duration::from_secs(5), session_rx.recv())
        .await
        .expect("accept timeout")
        .expect("session event");
    let SessionEvent::Accepted(accepted) = event else {
        panic!("expected an accepted session");
    };
    LoopbackSession {
        id: accepted.id,
        conn,
        metrics,
        _endpoint: endpoint,
        _shutdown: shutdown,
    }
}

fn start_loopback_server(
    server_id: u64,
    limits: &crate::limits::Limits,
    session_tx: tokio::sync::mpsc::Sender<crate::SessionEvent>,
) -> (
    Arc<crate::server_metrics::ServerMetrics>,
    crate::server_spawn::ShutdownOnDrop,
    u16,
) {
    use crate::server_metrics::ServerMetrics;
    use crate::server_spawn::{ShutdownOnDrop, spawn_server_instance};
    use crate::server_tls::build_default_dev_resolver;

    let metrics = Arc::new(ServerMetrics::default());
    let (shutdown_tx, port) = spawn_server_instance(crate::server_spawn::ServerSpawn {
        engine: std::sync::Arc::clone(crate::engine::for_tests()),
        limits: limits.clone(),
        session_tx: Some(session_tx),
        ..crate::server_spawn::ServerSpawn::local(
            server_id,
            Arc::clone(&metrics),
            build_default_dev_resolver().expect("resolver"),
        )
    })
    .expect("server start");
    (metrics, ShutdownOnDrop(Some(shutdown_tx)), port)
}

/// The receive loop counts each time it stops receiving for lack of session
/// room, not each wake while it still has none.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn one_parked_receive_loop_counts_one_skip_however_often_it_wakes() {
    let session = start_loopback_session(unique_registry_owner()).await;
    let state = crate::session_registry::for_tests()
        .get_datagram_send_state(&session.id)
        .expect("live session");
    let (metrics, sm, limits) = (&state.metrics, &state.session_metrics, &state.limits);
    let skipped = || metrics.datagrams_skipped_queue_full.load(Ordering::Relaxed);
    let settle = || tokio::time::sleep(Duration::from_millis(30));
    for round in 1..=2 {
        let full = limits.max_queued_bytes_per_session;
        sm.queued_bytes.store(full, Ordering::Relaxed);
        // Refused by the full session; then the loop parks before the next.
        session.conn.send_datagram(b"x").expect("send");
        let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
        while skipped() < round && tokio::time::Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        // The loop parks on its session's notifier; wake it there.
        for _ in 0..5 {
            sm.capacity_notify.notify_waiters();
            settle().await;
        }
        assert_eq!(skipped(), round, "wakes without room are the same park");
        sm.queued_bytes.store(0, Ordering::Relaxed);
        sm.capacity_notify.notify_waiters();
        settle().await;
    }
}

/// `maxDatagramSize` can be set above what the path carries. Such a payload is
/// refused as too long, at once, and the session keeps sending.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_payload_over_the_path_maximum_is_refused_and_the_session_keeps_sending() {
    let limits = crate::limits::Limits {
        max_datagram_size: 60_000,
        ..Default::default()
    };
    let owner = unique_registry_owner();
    let session = start_loopback_session_with(owner, &limits).await;
    let id = session.id.as_str();
    let over = vec![7u8; 20_000];
    let state = crate::session_registry::for_tests()
        .get_datagram_send_state(id)
        .expect("live session");
    assert!(state.conn.max_datagram_size().expect("datagrams") < over.len());

    assert_eq!(
        try_send_datagram_for_session(crate::session_registry::for_tests(), id, &over),
        Err(SendRefusal::QueueFull),
        "non-parking send"
    );
    let parked = send_datagram_for_session(crate::session_registry::for_tests(), id, &over)
        .await
        .unwrap_err();
    assert_eq!(parked.to_string(), "E_QUEUE_FULL", "parking send");
    let prepared = crate::datagram_batch::PreparedBatch {
        items: vec![b"first".to_vec(), over.clone(), b"never".to_vec()],
        truncated: None,
    };
    let place = admitted_batch(id, &prepared);
    let batch = send_datagram_batch_for_session(
        crate::session_registry::for_tests(),
        id,
        prepared,
        0,
        place,
    )
    .await;
    assert_eq!(
        (batch.sent, batch.code.as_deref()),
        (1, Some("E_QUEUE_FULL"))
    );
    let mirror = send_datagram_mirror_for_owner(
        crate::session_registry::for_tests(),
        owner,
        &[id.to_string()],
        &over,
        &session.metrics,
    );
    assert_eq!(mirror.sent, 0);

    // With no budget left a send that could never go out must not wait for it.
    let place = session_registry::SendLinePlace::join(&state.session_metrics);
    assert!(
        matches!(
            begin_datagram_send(crate::session_registry::for_tests(), id, &over),
            super::datagrams_park::DatagramSend::Settled(Err(SendRefusal::QueueFull))
        ),
        "refused at the call, behind a waiting send"
    );
    let prepared = crate::datagram_batch::PreparedBatch {
        items: vec![over.clone()],
        truncated: None,
    };
    let batch_place = admitted_batch(id, &prepared);
    let batch = tokio::time::timeout(
        Duration::from_millis(500),
        send_datagram_batch_for_session(
            crate::session_registry::for_tests(),
            id,
            prepared,
            0,
            batch_place,
        ),
    );
    let batch = batch.await.expect("batch refused without waiting");
    assert_eq!(batch.code.as_deref(), Some("E_QUEUE_FULL"));
    drop(place);
    assert_eq!(
        session
            .metrics
            .backpressure_wait_count
            .load(Ordering::Relaxed),
        0
    );
    assert_eq!(
        state.session_metrics.queued_bytes.load(Ordering::Relaxed),
        0
    );
    assert_eq!(
        try_send_datagram_for_session(crate::session_registry::for_tests(), id, b"last"),
        Ok(())
    );
    for expected in [b"first".as_slice(), b"last"] {
        let got = tokio::time::timeout(Duration::from_secs(5), session.conn.receive_datagram())
            .await
            .expect("delivered in time")
            .expect("session open");
        assert_eq!(&*got, expected);
    }
}

/// The peer must see WebTransport application code 0 on both halves of a
/// refused bidi stream. Read through quinn so the raw wire code is visible:
/// wtransport's `stopped()` reports raw 0 and mapped 0 alike.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn loopback_over_cap_bidi_refusal_puts_mapped_code_0_on_both_halves() {
    let limits = crate::limits::Limits {
        max_streams_per_session_bidi: 0,
        ..crate::limits::Limits::default()
    };
    let session = start_loopback_session_with(u64::MAX - 34, &limits).await;
    // WT_APPLICATION_ERROR_FIRST: application code 0 mapped for the wire.
    let mapped_zero = wtransport::quinn::VarInt::from_u64(0x52e4_a40f_a8db).unwrap();
    let (mut tx, mut rx) = session
        .conn
        .open_bi()
        .await
        .expect("open bi")
        .await
        .expect("bi");
    // The WebTransport stream header alone can trigger refusal before our
    // payload write. Inspect the raw STOP_SENDING code in either ordering.
    let send = tx.quic_stream_mut();
    let stopped = tokio::time::timeout(Duration::from_secs(5), async {
        match send.write_all(b"x").await {
            Err(wtransport::quinn::WriteError::Stopped(code)) => code,
            Ok(()) => send.stopped().await.expect("stop").expect("peer stop"),
            Err(error) => panic!("unexpected write error: {error:?}"),
        }
    })
    .await
    .expect("stop timeout");
    assert_eq!(stopped, mapped_zero);
    let mut buf = [0u8; 8];
    let read = tokio::time::timeout(Duration::from_secs(5), rx.quic_stream_mut().read(&mut buf))
        .await
        .expect("reset timeout");
    assert!(
        matches!(read, Err(wtransport::quinn::ReadError::Reset(code)) if code == mapped_zero),
        "{read:?}"
    );
    assert_eq!(
        session.metrics.limit_exceeded_count.load(Ordering::Relaxed),
        1
    );
    crate::session_registry::for_tests().close_session(&session.id, 0, "done");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn loopback_stream_discard_drains_real_streams_and_unblocks_parked_accepts() {
    let session = start_loopback_session(u64::MAX - 32).await;
    let id = session.id.clone();
    let conn = &session.conn;

    for tag in [b"drain-a".as_slice(), b"drain-b".as_slice()] {
        let (mut tx, _rx) = conn.open_bi().await.expect("open bi").await.expect("bi");
        tx.write_all(tag).await.expect("write");
        tx.finish().await.expect("finish");
    }
    assert_eq!(
        discard_bidi_streams_for_session(
            crate::session_registry::for_tests(),
            &id,
            Some(Duration::from_millis(1000))
        )
        .await
        .expect("bidi discard"),
        Some(2),
        "both queued bidi streams are consumed without N-API handles"
    );

    for tag in [b"uni-a".as_slice(), b"uni-b".as_slice()] {
        let mut tx = conn.open_uni().await.expect("open uni").await.expect("uni");
        tx.write_all(tag).await.expect("write");
        tx.finish().await.expect("finish");
    }
    assert_eq!(
        discard_uni_streams_for_session(
            crate::session_registry::for_tests(),
            &id,
            Some(Duration::from_millis(1000))
        )
        .await
        .expect("uni discard"),
        Some(2),
        "both queued uni streams are consumed without N-API handles"
    );

    // A parked accept must observe the lifecycle close signal, not hang.
    let session_registry::StreamAcceptState {
        closed: lifecycle_closed,
        closed_notify: lifecycle_notify,
        ..
    } = crate::session_registry::for_tests()
        .get_stream_accept_state(&id)
        .expect("accept state");
    let parked_id = id.clone();
    let parked_bidi = tokio::spawn(async move {
        accept_bidi_stream_for_session(crate::session_registry::for_tests(), &parked_id).await
    });
    let parked_id = id.clone();
    let parked_uni = tokio::spawn(async move {
        accept_uni_stream_for_session(crate::session_registry::for_tests(), &parked_id).await
    });
    tokio::time::sleep(Duration::from_millis(30)).await;
    lifecycle_closed.store(true, Ordering::Release);
    lifecycle_notify.notify_waiters();
    assert!(
        tokio::time::timeout(Duration::from_secs(5), parked_bidi)
            .await
            .expect("parked bidi accept must wake")
            .expect("join")
            .expect("accept")
            .is_none()
    );
    assert!(
        tokio::time::timeout(Duration::from_secs(5), parked_uni)
            .await
            .expect("parked uni accept must wake")
            .expect("join")
            .expect("accept")
            .is_none()
    );

    // Once closed, further accepts return immediately.
    assert!(
        accept_bidi_stream_for_session(crate::session_registry::for_tests(), &id)
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        accept_uni_stream_for_session(crate::session_registry::for_tests(), &id)
            .await
            .unwrap()
            .is_none()
    );

    crate::session_registry::for_tests().close_session(&id, 0, "done");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn loopback_datagram_discard_and_dead_connection_sends() {
    use crate::limits::Limits;

    let session = start_loopback_session(u64::MAX - 33).await;
    let server_id = u64::MAX - 33;
    let id = session.id.clone();
    let metrics = Arc::clone(&session.metrics);

    let queue_id = format!("{id}-queue");
    let session_registry::InsertedSession {
        dgram_tx,
        bidi_accept_tx: _bidi_tx,
        uni_accept_tx: _uni_tx,
        create_bi_rx: _create_bi_rx,
        create_uni_rx: _create_uni_rx,
        session_metrics: sm,
    } = crate::session_registry::for_tests().insert(
        queue_id.clone(),
        server_id,
        session.conn.clone(),
        Arc::clone(&metrics),
        Limits::default(),
        crate::session_registry::Arrival::Ordinary,
    );
    let enqueue = |payload: &[u8]| {
        let bytes = payload.len() as u64;
        assert!(
            metrics
                .try_reserve_queued_bytes_with_session(&sm.queued_bytes, bytes, 128, 128)
                .is_ok()
        );
        dgram_tx.try_send(session_registry::DatagramSlot::new(
            payload.to_vec(),
            Arc::clone(&sm),
            Arc::clone(&metrics),
            bytes,
        ))
    };

    enqueue(b"single").expect("enqueue single");
    assert_eq!(sm.queued_bytes.load(Ordering::Acquire), 6);
    assert_eq!(metrics.queued_bytes_global.load(Ordering::Acquire), 6);
    assert_eq!(
        discard_datagram_for_session(
            crate::session_registry::for_tests(),
            &queue_id,
            Some(Duration::from_millis(500))
        )
        .await
        .expect("bounded discard"),
        Some(true),
        "a bounded discard reports the datagram it dropped"
    );
    assert_eq!(
        sm.queued_bytes.load(Ordering::Acquire),
        0,
        "single discard retained session charge"
    );
    assert_eq!(metrics.queued_bytes_global.load(Ordering::Acquire), 0);
    enqueue(b"batch-a").expect("enqueue batch-a");
    enqueue(b"batch-b").expect("enqueue batch-b");
    assert_eq!(sm.queued_bytes.load(Ordering::Acquire), 14);
    assert_eq!(metrics.queued_bytes_global.load(Ordering::Acquire), 14);
    drop(dgram_tx);
    assert_eq!(
        discard_datagrams_for_session(crate::session_registry::for_tests(), &queue_id, None)
            .await
            .expect("unbounded batch discard"),
        Some(2),
        "an unbounded drain returns the count when the channel closes"
    );
    assert_eq!(sm.queued_bytes.load(Ordering::Relaxed), 0);
    assert_eq!(metrics.queued_bytes_global.load(Ordering::Acquire), 0);
    assert_eq!(
        discard_datagram_for_session(crate::session_registry::for_tests(), &queue_id, None)
            .await
            .expect("closed single discard"),
        None,
        "a closed queue reports null, not a false drop"
    );
    assert_eq!(
        discard_datagrams_for_session(crate::session_registry::for_tests(), &queue_id, None)
            .await
            .expect("closed batch discard"),
        None,
        "a closed empty queue reports null, not zero"
    );

    // A session marked closed fails the capacity reservation before the wire.
    let closed_id = format!("{id}-closed");
    crate::session_registry::for_tests().insert(
        closed_id.clone(),
        server_id,
        session.conn.clone(),
        Arc::clone(&metrics),
        Limits::default(),
        crate::session_registry::Arrival::Ordinary,
    );
    let session_registry::StreamAcceptState {
        closed: lifecycle_closed,
        ..
    } = crate::session_registry::for_tests()
        .get_stream_accept_state(&closed_id)
        .expect("accept state");
    lifecycle_closed.store(true, Ordering::Release);
    let err = send_datagram_for_session(crate::session_registry::for_tests(), &closed_id, b"x")
        .await
        .unwrap_err();
    assert_eq!(err.to_string(), "E_SESSION_CLOSED");

    // A dead connection surfaces as a closed session and is never counted.
    let dead_id = format!("{id}-dead");
    let session_registry::InsertedSession {
        session_metrics: dead_sm,
        ..
    } = crate::session_registry::for_tests().insert(
        dead_id.clone(),
        server_id,
        session.conn.clone(),
        Arc::clone(&metrics),
        Limits::default(),
        crate::session_registry::Arrival::Ordinary,
    );
    session.conn.close(wtransport::VarInt::from_u32(0), b"bye");
    let err = send_datagram_for_session(crate::session_registry::for_tests(), &dead_id, b"x")
        .await
        .unwrap_err();
    assert_eq!(err.to_string(), "E_SESSION_CLOSED");
    assert_eq!(
        dead_sm.datagrams_out.load(Ordering::Relaxed),
        0,
        "a failed send is not counted as delivered"
    );
    assert_eq!(
        dead_sm.queued_bytes.load(Ordering::Relaxed),
        0,
        "a failed send still releases its reservation"
    );

    crate::session_registry::for_tests().remove(&queue_id);
    crate::session_registry::for_tests().remove(&closed_id);
    crate::session_registry::for_tests().remove(&dead_id);
    crate::session_registry::for_tests().remove(&id);
}

/// The two properties that make a batched send safe rather than merely
/// fast: one deadline for the whole call, and a reservation per element.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn loopback_datagram_batch_shares_one_deadline_and_reserves_per_element() {
    use crate::datagram_batch::PreparedBatch;
    use crate::limits::Limits;

    let server_id = unique_registry_owner();
    let session = start_loopback_session(server_id).await;
    let id = session.id.clone();
    // The test aliases below send on the client connection. Use a separate
    // counter block from the real receiving server, which may concurrently
    // hold the whole delivered batch in its own unread queue.
    let metrics = Arc::new(crate::server_metrics::ServerMetrics::default());

    // A per-session budget an order of magnitude smaller than the batch's
    // total bytes still drains completely, because each element reserves,
    // sends and releases on its own. A `sum(len)` reservation here would
    // wait on a release that can never come — the park-forever class.
    let tight_id = format!("{id}-tight-budget");
    let tight = Limits {
        max_queued_bytes_per_session: 512,
        backpressure_timeout_ms: 2_000,
        ..Default::default()
    };
    let session_registry::InsertedSession {
        session_metrics: tight_sm,
        ..
    } = crate::session_registry::for_tests().insert(
        tight_id.clone(),
        server_id,
        session.conn.clone(),
        Arc::clone(&metrics),
        tight,
        crate::session_registry::Arrival::Ordinary,
    );
    let started = std::time::Instant::now();
    let result = send_datagram_batch_for_session(
        crate::session_registry::for_tests(),
        &tight_id,
        PreparedBatch {
            items: vec![vec![7u8; 100]; 256],
            truncated: None,
        },
        0,
        None,
    )
    .await;
    assert_eq!(
        (result.sent, result.code.as_deref()),
        (256, None),
        "256 × 100 B drains through a 512 B session budget one element at a time"
    );
    assert!(
        started.elapsed() < Duration::from_millis(2_000),
        "the batch must not have spent its backpressure deadline waiting"
    );
    assert_eq!(
        tight_sm.datagrams_out.load(Ordering::Relaxed),
        256,
        "every element is counted exactly once"
    );
    assert_eq!(
        tight_sm.queued_bytes.load(Ordering::Relaxed),
        0,
        "every element released its own reservation"
    );

    // A budget that stays full makes every reservation time out. The whole
    // call must cost one `backpressure_timeout_ms`, not one per element,
    // and it reports the index it stopped at.
    let starved_id = format!("{id}-starved");
    let starved = Limits {
        max_queued_bytes_per_session: 100,
        backpressure_timeout_ms: 150,
        ..Default::default()
    };
    let session_registry::InsertedSession {
        session_metrics: starved_sm,
        ..
    } = crate::session_registry::for_tests().insert(
        starved_id.clone(),
        server_id,
        session.conn.clone(),
        Arc::clone(&metrics),
        starved,
        crate::session_registry::Arrival::Ordinary,
    );
    assert!(
        metrics
            .try_reserve_queued_bytes_with_session(
                &starved_sm.queued_bytes,
                100,
                Limits::default().max_queued_bytes_global,
                100,
            )
            .is_ok()
    );
    let started = std::time::Instant::now();
    let result = send_datagram_batch_for_session(
        crate::session_registry::for_tests(),
        &starved_id,
        PreparedBatch {
            items: vec![vec![7u8; 100]; 32],
            truncated: None,
        },
        0,
        None,
    )
    .await;
    let elapsed = started.elapsed();
    assert_eq!(
        (result.sent, result.code.as_deref()),
        (0, Some("E_BACKPRESSURE_TIMEOUT")),
        "element 0 could never be reserved, so nothing after it was attempted"
    );
    assert!(
        (Duration::from_millis(145)..Duration::from_millis(1_500)).contains(&elapsed),
        "32 elements shared one 150 ms deadline; per-element deadlines would \
         have cost ~4.8 s, and this took {elapsed:?}"
    );

    // The same guarantee across the 256-element crossing cap. An array
    // longer than the cap becomes several of these calls, and each one used
    // to start a fresh deadline — so a 1024-element caller who made one
    // call bought four deadlines' worth of patience. The chunker reports
    // what the call has already spent and the deadline is what is left of
    // the budget, so a spent budget parks for nothing.
    let started = std::time::Instant::now();
    let later_chunk = send_datagram_batch_for_session(
        crate::session_registry::for_tests(),
        &starved_id,
        PreparedBatch {
            items: vec![vec![7u8; 100]; 32],
            truncated: None,
        },
        150,
        None,
    )
    .await;
    let elapsed = started.elapsed();
    assert_eq!(
        (later_chunk.sent, later_chunk.code.as_deref()),
        (0, Some("E_BACKPRESSURE_TIMEOUT")),
        "a chunk that starts with the call's budget already spent still \
         reports where it stopped"
    );
    assert!(
        elapsed < Duration::from_millis(75),
        "the budget was already spent, so this crossing must not park for a \
         second 150 ms deadline; it took {elapsed:?}"
    );

    assert_eq!(starved_sm.queued_bytes.load(Ordering::Acquire), 100);
    metrics.release_datagram_capacity(&starved_sm, 100);
    assert_eq!(metrics.queued_bytes_global.load(Ordering::Acquire), 0);
    // Oversize stops the batch at its own index.
    let sized_id = format!("{id}-sized");
    let sized = Limits {
        max_datagram_size: 64,
        ..Default::default()
    };
    let session_registry::InsertedSession {
        session_metrics: sized_sm,
        ..
    } = crate::session_registry::for_tests().insert(
        sized_id.clone(),
        server_id,
        session.conn.clone(),
        Arc::clone(&metrics),
        sized,
        crate::session_registry::Arrival::Ordinary,
    );
    let result = send_datagram_batch_for_session(
        crate::session_registry::for_tests(),
        &sized_id,
        PreparedBatch {
            items: vec![vec![1u8; 8], vec![2u8; 8], vec![3u8; 4096], vec![4u8; 8]],
            truncated: None,
        },
        0,
        None,
    )
    .await;
    assert_eq!(
        (result.sent, result.code.as_deref()),
        (2, Some("E_QUEUE_FULL")),
        "the oversize element is at index 2 == sent, and index 3 was not attempted"
    );
    assert_eq!(
        sized_sm.datagrams_out.load(Ordering::Acquire),
        2,
        "no datagram sent beyond oversized element"
    );
    assert_eq!(sized_sm.queued_bytes.load(Ordering::Acquire), 0);
    assert_eq!(metrics.queued_bytes_global.load(Ordering::Acquire), 0);
    let single = send_datagram_for_session(
        crate::session_registry::for_tests(),
        &sized_id,
        &vec![3u8; 4096],
    )
    .await
    .unwrap_err();
    assert_eq!(
        single.to_string().as_str(),
        result.code.as_deref().expect("batch code"),
        "the batch may not invent a code the single-datagram path does not use"
    );

    // A missing session is an envelope, never a rejection.
    let gone = send_datagram_batch_for_session(
        crate::session_registry::for_tests(),
        "missing-batch",
        PreparedBatch {
            items: vec![vec![1u8; 8]],
            truncated: None,
        },
        0,
        None,
    )
    .await;
    assert_eq!(
        (gone.sent, gone.code.as_deref()),
        (0, Some("E_SESSION_CLOSED"))
    );

    crate::session_registry::for_tests().remove(&tight_id);
    crate::session_registry::for_tests().remove(&starved_id);
    crate::session_registry::for_tests().remove(&sized_id);
    crate::session_registry::for_tests().remove(&id);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn loopback_covers_datagram_stream_and_stats_paths() {
    use crate::SessionEvent;
    use crate::client::insecure_loopback_client_config;
    use crate::limits::Limits;
    use crate::server_metrics::ServerMetrics;
    use crate::server_spawn::{ShutdownOnDrop, spawn_server_instance};
    use crate::server_tls::build_default_dev_resolver;
    use crate::session_registry;

    let server_id = u64::MAX - 30;
    let metrics = Arc::new(ServerMetrics::default());
    let (session_tx, mut session_rx) = tokio::sync::mpsc::channel(8);

    let (shutdown_tx, port) = spawn_server_instance(crate::server_spawn::ServerSpawn {
        engine: std::sync::Arc::clone(crate::engine::for_tests()),
        session_tx: Some(session_tx),
        ..crate::server_spawn::ServerSpawn::local(
            server_id,
            Arc::clone(&metrics),
            build_default_dev_resolver().expect("resolver"),
        )
    })
    .expect("server start");
    assert_ne!(port, 0, "OS must assign a non-zero ephemeral port");
    let _shutdown = ShutdownOnDrop(Some(shutdown_tx));

    let client_cfg = insecure_loopback_client_config().expect("client cfg");
    let endpoint = wtransport::Endpoint::client(client_cfg).expect("client endpoint");
    let url = format!("https://127.0.0.1:{}/", port);
    let client_conn = endpoint.connect(url).await.expect("connect");

    let event = tokio::time::timeout(Duration::from_secs(5), session_rx.recv())
        .await
        .expect("accept timeout")
        .expect("session event");
    let SessionEvent::Accepted(accepted) = event else {
        panic!("expected Accepted, got {event:?}");
    };
    let id = accepted.id.clone();
    send_datagram_for_session(crate::session_registry::for_tests(), &id, b"ping")
        .await
        .expect("send datagram");
    let oversized = vec![0u8; 10_000];
    let queue_err =
        send_datagram_for_session(crate::session_registry::for_tests(), &id, &oversized)
            .await
            .unwrap_err();
    assert_eq!(queue_err.to_string(), "E_QUEUE_FULL");

    // The promise-free send: same outcomes, no N-API future, and it does
    // not count against the parking-path exposure meter.
    let async_sends_before = metrics
        .datagram_sends_async
        .load(std::sync::atomic::Ordering::Relaxed);
    assert_eq!(
        try_send_datagram_for_session(crate::session_registry::for_tests(), &id, b"sync-ping"),
        Ok(()),
        "a send with budget must be served without a promise"
    );
    assert_eq!(
        try_send_datagram_for_session(crate::session_registry::for_tests(), &id, &oversized),
        Err(SendRefusal::QueueFull)
    );
    assert_eq!(
        try_send_datagram_for_session(
            crate::session_registry::for_tests(),
            "missing-loopback",
            b"x"
        ),
        Err(SendRefusal::SessionClosed)
    );
    assert_eq!(
        metrics
            .datagram_sends_async
            .load(std::sync::atomic::Ordering::Relaxed),
        async_sends_before,
        "the synchronous path must not count as a parking send"
    );

    wait_session_stream_capacity(
        crate::session_registry::for_tests(),
        id.clone().into(),
        200,
        crate::client_stream::StreamKind::Bidi,
    )
    .await
    .expect("bidi capacity");
    wait_session_stream_capacity(
        crate::session_registry::for_tests(),
        id.clone().into(),
        200,
        crate::client_stream::StreamKind::Uni,
    )
    .await
    .expect("uni capacity");

    let _bidi = create_bidi_stream_for_session(
        crate::session_registry::for_tests(),
        &id,
        crate::session_registry::OpenAttempt::First,
    )
    .await
    .expect("create bidi");
    let _uni = create_uni_stream_for_session(
        crate::session_registry::for_tests(),
        &id,
        crate::session_registry::OpenAttempt::First,
    )
    .await
    .expect("create uni");

    // Missing-session paths for accept/read helpers.
    assert!(
        read_datagram_for_session(crate::session_registry::for_tests(), "missing-loopback")
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        accept_bidi_stream_for_session(crate::session_registry::for_tests(), "missing-loopback")
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        accept_uni_stream_for_session(crate::session_registry::for_tests(), "missing-loopback")
            .await
            .unwrap()
            .is_none()
    );
    let closed = send_datagram_for_session(
        crate::session_registry::for_tests(),
        "missing-loopback",
        b"x",
    )
    .await
    .unwrap_err();
    assert_eq!(closed.to_string(), "E_SESSION_CLOSED");

    // The 0-RTT state outlives the registry entry for whoever holds it.
    let early_id = format!("{id}-0rtt");
    let _early = crate::session_registry::for_tests().insert(
        early_id.clone(),
        server_id,
        client_conn.clone(),
        Arc::clone(&metrics),
        Limits::default(),
        crate::session_registry::Arrival::EarlyData,
    );
    let zero_rtt = crate::session_registry::for_tests()
        .zero_rtt_state(&early_id)
        .expect("entry");
    assert_eq!(zero_rtt.get(), session_registry::ZeroRtt::Early);
    zero_rtt.confirm();
    assert_eq!(zero_rtt.get(), session_registry::ZeroRtt::Confirmed);
    crate::session_registry::for_tests().remove(&early_id);
    assert!(
        crate::session_registry::for_tests()
            .zero_rtt_state(&early_id)
            .is_none()
    );
    assert_eq!(zero_rtt.get(), session_registry::ZeroRtt::Confirmed);

    // Client-side registry insert exercises read/create error + datagram dequeue.
    let client_id = format!("{id}-client");
    let tight = Limits {
        max_queued_bytes_global: 1,
        max_queued_bytes_per_session: 1,
        backpressure_timeout_ms: 1,
        ..Limits::default()
    };
    let session_registry::InsertedSession {
        dgram_tx: _dgram_tx,
        bidi_accept_tx: _bidi_accept_tx,
        uni_accept_tx: _uni_accept_tx,
        create_bi_rx,
        create_uni_rx,
        session_metrics: sm,
    } = crate::session_registry::for_tests().insert(
        client_id.clone(),
        server_id,
        client_conn.clone(),
        Arc::clone(&metrics),
        tight,
        crate::session_registry::Arrival::Ordinary,
    );
    drop(create_bi_rx);
    drop(create_uni_rx);
    for target in [client_id.as_str(), "missing-create"] {
        assert_eq!(
            create_bidi_stream_for_session(
                crate::session_registry::for_tests(),
                target,
                crate::session_registry::OpenAttempt::First
            )
            .await
            .err()
            .expect("no bidi handler")
            .to_string(),
            "E_SESSION_CLOSED"
        );
        assert_eq!(
            create_uni_stream_for_session(
                crate::session_registry::for_tests(),
                target,
                crate::session_registry::OpenAttempt::First
            )
            .await
            .err()
            .expect("no uni handler")
            .to_string(),
            "E_SESSION_CLOSED"
        );
    }

    // Zero timeout while over capacity hits the deadline branch before sleep.
    let notify = Arc::new(Notify::new());
    let deadline_err = wait_stream_kind_capacity_with_timeout(
        0,
        crate::client_stream::StreamKind::Bidi,
        &mut || {
            Some(StreamCapacityView {
                global_active: 0,
                max_global: 10,
                bidi_active: 2,
                uni_active: 0,
                max_bidi: 2,
                max_uni: 2,
                global_notify: Arc::new(Notify::new()),
                notify: Arc::clone(&notify),
            })
        },
    )
    .await
    .unwrap_err();
    assert_eq!(deadline_err.to_string(), "E_BACKPRESSURE_TIMEOUT");

    // No budget: the synchronous send declines instead of waiting, and only
    // the fallback pays for a promise — which is exactly what the counter
    // is there to report. The one byte the budget holds is taken, so the
    // one-byte send waits rather than failing as larger than the budget.
    assert!(
        metrics
            .try_reserve_queued_bytes_with_session(&sm.queued_bytes, 1, 1, 1)
            .is_ok()
    );
    assert_eq!(
        try_send_datagram_for_session(crate::session_registry::for_tests(), &client_id, b"a"),
        Err(SendRefusal::WouldBlock),
        "a send with no budget must decline rather than block the JS thread"
    );
    let async_sends_before_fallback = metrics
        .datagram_sends_async
        .load(std::sync::atomic::Ordering::Relaxed);
    let timeout_err =
        send_datagram_for_session(crate::session_registry::for_tests(), &client_id, b"a")
            .await
            .unwrap_err();
    assert_eq!(timeout_err.to_string(), "E_BACKPRESSURE_TIMEOUT");
    assert_eq!(
        metrics
            .datagram_sends_async
            .load(std::sync::atomic::Ordering::Relaxed),
        async_sends_before_fallback + 1,
        "the parking send must count itself"
    );
    let too_large_err =
        send_datagram_for_session(crate::session_registry::for_tests(), &client_id, b"ab")
            .await
            .unwrap_err();
    assert_eq!(
        too_large_err.to_string(),
        "E_QUEUE_FULL",
        "a send larger than the session budget can never wait its way in"
    );
    crate::server_metrics::ServerMetrics::release_session_queued_bytes(
        &sm.queued_bytes,
        &metrics,
        1,
    );

    // The one-byte cap above is intentionally too small for these payloads.
    // Charge a separate receive fixture rather than forging unreserved slots.
    let queued_id = format!("{id}-charged-reads");
    let session_registry::InsertedSession {
        dgram_tx,
        session_metrics: sm,
        ..
    } = crate::session_registry::for_tests().insert(
        queued_id.clone(),
        server_id,
        client_conn.clone(),
        Arc::clone(&metrics),
        Limits::default(),
        crate::session_registry::Arrival::Ordinary,
    );
    let charged = |data: Vec<u8>| {
        let bytes = data.len() as u64;
        assert!(
            metrics
                .try_reserve_queued_bytes_with_session(&sm.queued_bytes, bytes, 128, 128)
                .is_ok()
        );
        session_registry::DatagramSlot::new(data, Arc::clone(&sm), Arc::clone(&metrics), bytes)
    };
    let slot = charged(b"queued".to_vec());
    assert_eq!(sm.queued_bytes.load(Ordering::Acquire), 6);
    dgram_tx.send(slot).await.expect("enqueue datagram");
    let got = read_datagram_for_session(crate::session_registry::for_tests(), &queued_id)
        .await
        .expect("read")
        .expect("payload");
    assert_eq!(got.as_ref(), b"queued");

    assert_eq!(sm.queued_bytes.load(Ordering::Acquire), 0);
    let discard_slot = charged(b"discard".to_vec());
    assert_eq!(sm.queued_bytes.load(Ordering::Acquire), 7);
    dgram_tx
        .send(discard_slot)
        .await
        .expect("enqueue discard datagram");
    assert!(
        discard_datagram_for_session(crate::session_registry::for_tests(), &queued_id, None)
            .await
            .expect("discard")
            .expect("discard result")
    );
    assert_eq!(sm.queued_bytes.load(Ordering::Relaxed), 0);
    assert_eq!(metrics.queued_bytes_global.load(Ordering::Acquire), 0);

    for data in [b"batch-a".to_vec(), b"batch-b".to_vec()] {
        dgram_tx
            .send(charged(data))
            .await
            .expect("enqueue batch datagram");
    }
    assert_eq!(sm.queued_bytes.load(Ordering::Acquire), 14);
    assert_eq!(metrics.queued_bytes_global.load(Ordering::Acquire), 14);
    assert_eq!(
        discard_datagrams_for_session(
            crate::session_registry::for_tests(),
            &queued_id,
            Some(Duration::from_millis(1))
        )
        .await
        .expect("batch discard")
        .expect("batch discard result"),
        2
    );
    assert_eq!(sm.queued_bytes.load(Ordering::Relaxed), 0);
    assert_eq!(metrics.queued_bytes_global.load(Ordering::Acquire), 0);
    assert_eq!(
        discard_datagram_for_session(
            crate::session_registry::for_tests(),
            &queued_id,
            Some(Duration::from_millis(1))
        )
        .await
        .expect("bounded discard"),
        Some(false)
    );

    crate::session_registry::for_tests().remove(&queued_id);
    // Closed-session path for reserve: mark closed then attempt send.
    crate::session_registry::for_tests().abort_session(&client_id, 0, b"closed");
    // Re-insert for read/accept closed-channel paths.
    let loose = Limits::default();
    let session_registry::InsertedSession {
        dgram_tx,
        bidi_accept_tx,
        uni_accept_tx,
        create_bi_rx,
        create_uni_rx,
        session_metrics: _sm2,
    } = crate::session_registry::for_tests().insert(
        client_id.clone(),
        server_id,
        client_conn.clone(),
        Arc::clone(&metrics),
        loose,
        crate::session_registry::Arrival::Ordinary,
    );
    drop(create_bi_rx);
    drop(create_uni_rx);
    drop(bidi_accept_tx);
    drop(uni_accept_tx);
    assert!(
        accept_bidi_stream_for_session(crate::session_registry::for_tests(), &client_id)
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        accept_uni_stream_for_session(crate::session_registry::for_tests(), &client_id)
            .await
            .unwrap()
            .is_none()
    );
    drop(dgram_tx);
    assert!(
        read_datagram_for_session(crate::session_registry::for_tests(), &client_id)
            .await
            .unwrap()
            .is_none()
    );

    drop(_shutdown);
    drop(client_conn);
    crate::session_registry::for_tests().remove(&client_id);
}

// A scheduled task that has not started yet could return EOF on a missing
// registry entry. Establish actual enrollment before firing the sole wake.
fn after_datagram_wake<T>(op: impl std::future::Future<Output = T>, trigger: impl FnOnce()) -> T {
    use std::task::{Context, Poll, Wake, Waker};
    #[derive(Default)]
    struct Observed(AtomicBool);
    impl Wake for Observed {
        fn wake(self: Arc<Self>) {
            self.0.store(true, Ordering::Release)
        }
    }
    let observed = Arc::new(Observed::default());
    let waker = Waker::from(observed.clone());
    let mut cx = Context::from_waker(&waker);
    let mut op = std::pin::pin!(op);
    assert!(
        op.as_mut().poll(&mut cx).is_pending(),
        "empty queue did not park"
    );
    assert!(!observed.0.load(Ordering::Acquire));
    let start = Instant::now();
    trigger();
    assert!(
        observed.0.load(Ordering::Acquire),
        "parked datagram operation missed wake"
    );
    let Poll::Ready(value) = op.as_mut().poll(&mut cx) else {
        panic!("still pending after datagram wake")
    };
    assert!(start.elapsed() < Duration::from_secs(1));
    value
}

/// A read parked on an empty datagram queue must observe the sticky close
/// flag, not sit there until the ingress task happens to drop its sender.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn close_while_parked_wakes_the_legacy_datagram_read() {
    use crate::limits::Limits;

    let session = start_loopback_session(u64::MAX - 40).await;
    let id = format!("{}-legacy-parked", session.id);
    // Holding the sender for the whole test is the point: the read must
    // wake from the lifecycle signal alone.
    let session_registry::InsertedSession {
        dgram_tx: _dgram_tx,
        bidi_accept_tx: _b,
        uni_accept_tx: _u,
        create_bi_rx: _cb,
        create_uni_rx: _cu,
        session_metrics: _sm,
    } = crate::session_registry::for_tests().insert(
        id.clone(),
        u64::MAX - 40,
        session.conn.clone(),
        Arc::clone(&session.metrics),
        Limits::default(),
        crate::session_registry::Arrival::Ordinary,
    );

    let got = after_datagram_wake(
        read_datagram_for_session(crate::session_registry::for_tests(), &id),
        || crate::session_registry::for_tests().remove(&id),
    )
    .expect("read");
    assert!(got.is_none(), "a closed session reads as EOF");

    crate::session_registry::for_tests().close_session(&session.id, 0, "done");
}

/// The deadline-free discard drains are N-API futures like any other, so
/// they have to end on the session closing rather than on the last sender
/// being dropped. One that waits on the channel alone stays unsettled for
/// as long as the ingress task lives, and an unsettled N-API future keeps
/// the host event loop referenced after `server.close()` has resolved.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn deadline_free_discards_wake_on_close_not_on_the_last_sender() {
    use crate::limits::Limits;

    let server_id = unique_registry_owner();
    let session = start_loopback_session(server_id).await;
    for (suffix, drain) in [("single", false), ("bulk", true)] {
        let id = format!("{}-discard-parked-{suffix}", session.id);
        // Held for the whole test: only the lifecycle signal may end these.
        let session_registry::InsertedSession {
            dgram_tx: _dgram_tx,
            bidi_accept_tx: _b,
            uni_accept_tx: _u,
            create_bi_rx: _cb,
            create_uni_rx: _cu,
            session_metrics: _sm,
        } = crate::session_registry::for_tests().insert(
            id.clone(),
            server_id,
            session.conn.clone(),
            Arc::clone(&session.metrics),
            Limits::default(),
            crate::session_registry::Arrival::Ordinary,
        );

        let ended_as_eof = if drain {
            after_datagram_wake(
                discard_datagrams_for_session(crate::session_registry::for_tests(), &id, None),
                || crate::session_registry::for_tests().remove(&id),
            )
            .expect("bulk")
            .is_none()
        } else {
            after_datagram_wake(
                discard_datagram_for_session(crate::session_registry::for_tests(), &id, None),
                || crate::session_registry::for_tests().remove(&id),
            )
            .expect("single")
            .is_none()
        };
        assert!(ended_as_eof, "a closed session drains as EOF ({suffix})");
    }

    crate::session_registry::for_tests().close_session(&session.id, 0, "done");
}

/// A datagram queue plus the lifecycle signals a reader parks on, without
/// a live QUIC session behind it.
#[derive(Clone)]
struct TestDatagramQueue {
    tx: tokio::sync::mpsc::Sender<session_registry::DatagramSlot>,
    rx: Arc<tokio::sync::Mutex<tokio::sync::mpsc::Receiver<session_registry::DatagramSlot>>>,
    closed: Arc<AtomicBool>,
    lifecycle_notify: Arc<Notify>,
    metrics: Arc<crate::server_metrics::ServerMetrics>,
    session_metrics: Arc<SessionMetrics>,
}

impl TestDatagramQueue {
    fn new(capacity: usize) -> Self {
        let (tx, rx) = tokio::sync::mpsc::channel(capacity);
        Self {
            tx,
            rx: Arc::new(tokio::sync::Mutex::new(rx)),
            closed: Arc::new(AtomicBool::new(false)),
            lifecycle_notify: Arc::new(Notify::new()),
            metrics: Arc::new(crate::server_metrics::ServerMetrics::default()),
            session_metrics: Arc::new(SessionMetrics::default()),
        }
    }

    fn slot(&self, data: Vec<u8>, reserved: u64) -> session_registry::DatagramSlot {
        session_registry::DatagramSlot::new(
            data,
            Arc::clone(&self.session_metrics),
            Arc::clone(&self.metrics),
            reserved,
        )
    }

    fn queue(&self, data: &[u8]) {
        let charge = data.len() as u64;
        assert!(
            self.metrics
                .try_reserve_queued_bytes_with_session(
                    &self.session_metrics.queued_bytes,
                    charge,
                    128,
                    128
                )
                .is_ok()
        );
        assert!(
            self.tx.try_send(self.slot(data.to_vec(), charge)).is_ok(),
            "test queue must accept the datagram"
        );
    }

    async fn read(&self, max: u32) -> Option<Vec<bytes::Bytes>> {
        tokio::time::timeout(
            Duration::from_secs(1),
            read_datagram_batch_from_state(&self.rx, &self.closed, &self.lifecycle_notify, max),
        )
        .await
        .expect("bounded fixture read")
    }
}

#[test]
fn batch_max_is_clamped_into_range() {
    assert_eq!(clamp_batch_max(0), 1);
    assert_eq!(clamp_batch_max(1), 1);
    assert_eq!(clamp_batch_max(64), 64);
    assert_eq!(clamp_batch_max(256), 256);
    assert_eq!(clamp_batch_max(257), 256);
    assert_eq!(clamp_batch_max(u32::MAX), 256);
}

#[tokio::test(flavor = "current_thread")]
async fn batch_read_blocks_for_the_first_item_then_drains_the_queue_in_order() {
    let queue = TestDatagramQueue::new(8);
    let batch = after_datagram_wake(queue.read(8), || {
        for tag in [b"a", b"b", b"c"] {
            queue.queue(tag);
        }
    })
    .expect("a queued batch is never null");
    assert_eq!(
        batch,
        vec![b"a".to_vec(), b"b".to_vec(), b"c".to_vec()],
        "the drain preserves arrival order"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn batch_read_stops_at_the_clamped_cap_and_leaves_the_rest_queued() {
    let queue = TestDatagramQueue::new(16);
    for i in 0..10u8 {
        queue.queue(&[i]);
    }

    let first = queue.read(4).await.expect("a queued batch is never null");
    assert_eq!(first, (0..4u8).map(|i| vec![i]).collect::<Vec<_>>());
    let rest = queue.read(64).await.expect("a queued batch is never null");
    assert_eq!(rest, (4..10u8).map(|i| vec![i]).collect::<Vec<_>>());
    queue.queue(b"x");
    queue.queue(b"y");
    assert_eq!(
        queue.read(0).await.unwrap(),
        vec![b"x".to_vec()],
        "zero must take one live item"
    );
    assert_eq!(queue.read(1).await.unwrap(), vec![b"y".to_vec()]);
    assert_eq!(queue.metrics.queued_bytes_global.load(Ordering::Acquire), 0);
}

#[tokio::test(flavor = "current_thread")]
async fn batch_read_delivers_a_partial_batch_before_reporting_eof() {
    let queue = TestDatagramQueue::new(8);
    queue.queue(b"x");
    queue.queue(b"y");

    let TestDatagramQueue {
        tx,
        rx,
        closed,
        lifecycle_notify,
        ..
    } = queue;
    drop(tx);

    let batch = tokio::time::timeout(
        Duration::from_secs(1),
        read_datagram_batch_from_state(&rx, &closed, &lifecycle_notify, 8),
    )
    .await
    .expect("bounded batch lookup")
    .expect("the queued remainder is delivered before EOF");
    assert_eq!(batch, vec![b"x".to_vec(), b"y".to_vec()]);
    assert!(
        tokio::time::timeout(
            Duration::from_secs(1),
            read_datagram_batch_from_state(&rx, &closed, &lifecycle_notify, 8)
        )
        .await
        .expect("bounded batch lookup")
        .is_none(),
        "EOF with no items is null, never an empty array"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn batch_read_is_null_for_a_missing_session() {
    assert!(
        tokio::time::timeout(
            Duration::from_secs(1),
            read_datagram_batch_for_session(
                crate::session_registry::for_tests(),
                "missing-batch",
                8
            )
        )
        .await
        .expect("bounded batch lookup")
        .unwrap()
        .is_none()
    );
    assert!(
        tokio::time::timeout(
            Duration::from_secs(1),
            read_datagram_batch_for_session(
                crate::session_registry::for_tests(),
                "missing-batch",
                0
            )
        )
        .await
        .expect("bounded batch lookup")
        .unwrap()
        .is_none()
    );
}

// A batch handed to JavaScript is memory that the queue no longer accounts
// for: its reservations are released the moment the slots are taken.
// Check one actual pull. JS lifecycle tests cover serial consumption.
#[tokio::test(flavor = "current_thread")]
async fn a_held_batch_bounds_in_flight_datagrams_to_one_channel_plus_one_batch() {
    const PAYLOAD: u64 = 1000;
    const GLOBAL_MAX: u64 = 1 << 24;
    const SESSION_MAX: u64 = 1 << 24;

    let capacity = session_registry::DGRAM_CHANNEL_CAPACITY;
    assert_eq!(capacity, 2048, "the in-flight bound is stated against 2048");
    let queue = TestDatagramQueue::new(capacity);
    let reserve = || {
        assert!(
            queue
                .metrics
                .try_reserve_queued_bytes_with_session(
                    &queue.session_metrics.queued_bytes,
                    PAYLOAD,
                    GLOBAL_MAX,
                    SESSION_MAX,
                )
                .is_ok()
        );
    };
    let full_slot = || queue.slot(vec![0u8; PAYLOAD as usize], PAYLOAD);
    let global = Arc::clone(&queue.metrics);
    let local = Arc::clone(&queue.session_metrics);
    let check_charged = |slots: u64| {
        assert_eq!(
            local.queued_bytes.load(Ordering::Acquire),
            slots * PAYLOAD,
            "local queued charge"
        );
        assert_eq!(
            global.queued_bytes_global.load(Ordering::Acquire),
            slots * PAYLOAD,
            "global queued charge"
        );
    };

    for _ in 0..capacity {
        reserve();
        assert!(queue.tx.try_send(full_slot()).is_ok());
    }
    reserve();
    assert!(
        matches!(
            queue.tx.try_send(full_slot()),
            Err(tokio::sync::mpsc::error::TrySendError::Full(_))
        ),
        "the channel is full at capacity"
    );
    check_charged(2048);
    let batch = queue.read(512).await.expect("a full queue yields a batch");
    assert_eq!(batch.len(), 256, "512 clamps to the 256-item cap");
    check_charged(1792);
    for _ in 0..batch.len() {
        reserve();
        assert!(queue.tx.try_send(full_slot()).is_ok());
    }
    reserve();
    assert!(
        matches!(
            queue.tx.try_send(full_slot()),
            Err(tokio::sync::mpsc::error::TrySendError::Full(_))
        ),
        "the refilled channel is full again"
    );
    assert_eq!(
        queue.rx.try_lock().unwrap().len() + batch.len(),
        2048 + 256,
        "one full channel and one retained batch in this pull"
    );
    assert_eq!(
        queue.session_metrics.queued_bytes.load(Ordering::Relaxed),
        capacity as u64 * PAYLOAD,
        "reservations cover only the refilled native queue, not the held batch"
    );
    check_charged(2048);
    drop(queue);
    check_charged(0);
    assert!(batch.iter().all(|data| data.len() == PAYLOAD as usize));
}

/// The batch read must park on the lifecycle signal for the same reason the
/// legacy read does: nothing else wakes it when the session goes away.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn close_while_parked_wakes_the_batch_datagram_read() {
    use crate::limits::Limits;

    let server_id = unique_registry_owner();
    let session = start_loopback_session(server_id).await;
    let id = format!("{}-batch-parked", session.id);
    let session_registry::InsertedSession {
        dgram_tx: _dgram_tx,
        bidi_accept_tx: _b,
        uni_accept_tx: _u,
        create_bi_rx: _cb,
        create_uni_rx: _cu,
        session_metrics: _sm,
    } = crate::session_registry::for_tests().insert(
        id.clone(),
        server_id,
        session.conn.clone(),
        Arc::clone(&session.metrics),
        Limits::default(),
        crate::session_registry::Arrival::Ordinary,
    );

    let got = after_datagram_wake(
        read_datagram_batch_for_session(crate::session_registry::for_tests(), &id, 32),
        || crate::session_registry::for_tests().remove(&id),
    )
    .expect("read");
    assert!(got.is_none(), "a closed session reads as EOF");

    crate::session_registry::for_tests().close_session(&session.id, 0, "done");
}

/// Documented semantic deviation: a closed session discards whatever is
/// still queued instead of draining it first. Both read lanes must agree.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_closed_session_drops_queued_datagrams_instead_of_draining_them() {
    use crate::limits::Limits;

    let session = start_loopback_session(u64::MAX - 42).await;

    let legacy_id = format!("{}-legacy-drop", session.id);
    let session_registry::InsertedSession {
        dgram_tx: legacy_tx,
        session_metrics: legacy_sm,
        ..
    } = crate::session_registry::for_tests().insert(
        legacy_id.clone(),
        u64::MAX - 42,
        session.conn.clone(),
        Arc::clone(&session.metrics),
        Limits::default(),
        crate::session_registry::Arrival::Ordinary,
    );
    let session_registry::DatagramReadState {
        rx: legacy_rx,
        closed: legacy_closed,
        ..
    } = crate::session_registry::for_tests()
        .get_datagram_read_state(&legacy_id)
        .expect("read state");
    assert_eq!(
        legacy_tx.max_capacity(),
        2048,
        "actual server ingress capacity"
    );
    for i in 0..3u8 {
        assert!(
            session
                .metrics
                .try_reserve_queued_bytes_with_session(&legacy_sm.queued_bytes, 1, 128, 128)
                .is_ok()
        );
        assert!(
            legacy_tx
                .try_send(session_registry::DatagramSlot::new(
                    vec![i],
                    Arc::clone(&legacy_sm),
                    Arc::clone(&session.metrics),
                    1
                ))
                .is_ok()
        );
    }
    // The registry entry is still present: this is the window in which a
    // reader finds the state after the close signal is already stored.
    legacy_closed.store(true, Ordering::Release);
    let got = tokio::time::timeout(
        Duration::from_secs(1),
        read_datagram_for_session(crate::session_registry::for_tests(), &legacy_id),
    )
    .await
    .expect("a closed session must not park the legacy read")
    .expect("read");
    assert!(
        got.is_none(),
        "the legacy read reports EOF instead of draining the remainder"
    );
    assert_eq!(
        legacy_rx.try_lock().unwrap().len(),
        3,
        "all queued datagrams remained unread at EOF"
    );
    assert_eq!(legacy_sm.queued_bytes.load(Ordering::Acquire), 3);
    drop(legacy_rx);
    crate::session_registry::for_tests().remove(&legacy_id);
    assert_eq!(legacy_sm.queued_bytes.load(Ordering::Acquire), 0);
    assert_eq!(
        session.metrics.queued_bytes_global.load(Ordering::Acquire),
        0
    );

    let batch_id = format!("{}-batch-drop", session.id);
    let session_registry::InsertedSession {
        dgram_tx: batch_tx,
        session_metrics: batch_sm,
        ..
    } = crate::session_registry::for_tests().insert(
        batch_id.clone(),
        u64::MAX - 42,
        session.conn.clone(),
        Arc::clone(&session.metrics),
        Limits::default(),
        crate::session_registry::Arrival::Ordinary,
    );
    let session_registry::DatagramReadState {
        rx: batch_rx,
        closed: batch_closed,
        ..
    } = crate::session_registry::for_tests()
        .get_datagram_read_state(&batch_id)
        .expect("read state");
    assert_eq!(
        batch_tx.max_capacity(),
        2048,
        "actual server ingress capacity"
    );
    for i in 0..3u8 {
        assert!(
            session
                .metrics
                .try_reserve_queued_bytes_with_session(&batch_sm.queued_bytes, 1, 128, 128)
                .is_ok()
        );
        assert!(
            batch_tx
                .try_send(session_registry::DatagramSlot::new(
                    vec![i],
                    Arc::clone(&batch_sm),
                    Arc::clone(&session.metrics),
                    1
                ))
                .is_ok()
        );
    }
    batch_closed.store(true, Ordering::Release);
    let got = tokio::time::timeout(
        Duration::from_secs(1),
        read_datagram_batch_for_session(crate::session_registry::for_tests(), &batch_id, 8),
    )
    .await
    .expect("a closed session must not park the batch read")
    .expect("read");
    assert!(
        got.is_none(),
        "the batch read reports EOF instead of draining the remainder"
    );
    assert_eq!(
        batch_rx.try_lock().unwrap().len(),
        3,
        "all queued datagrams remained unread at EOF"
    );
    assert_eq!(batch_sm.queued_bytes.load(Ordering::Acquire), 3);
    drop(batch_rx);
    crate::session_registry::for_tests().remove(&batch_id);
    assert_eq!(batch_sm.queued_bytes.load(Ordering::Acquire), 0);
    assert_eq!(
        session.metrics.queued_bytes_global.load(Ordering::Acquire),
        0
    );

    crate::session_registry::for_tests().close_session(&session.id, 0, "done");
}

#[test]
fn datagram_permit_queues_while_room_remains() {
    let (tx, mut rx) = tokio::sync::mpsc::channel::<u8>(1);
    match reserve_datagram_permit(&tx) {
        DatagramPermit::Queued(permit) => permit.send(7),
        _ => panic!("an empty channel must hand out a permit"),
    }
    assert_eq!(rx.try_recv().ok(), Some(7));
}

#[test]
fn datagram_permit_drops_when_channel_full() {
    let (tx, _rx) = tokio::sync::mpsc::channel::<u8>(1);
    tx.try_send(1).expect("fill");
    assert!(matches!(
        reserve_datagram_permit(&tx),
        DatagramPermit::Dropped
    ));
}

#[test]
fn datagram_permit_reports_closed_receiver() {
    let (tx, rx) = tokio::sync::mpsc::channel::<u8>(1);
    drop(rx);
    assert!(matches!(
        reserve_datagram_permit(&tx),
        DatagramPermit::Closed
    ));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn loopback_datagram_mirror_and_native_stream_probes_cover_paths() {
    tokio::time::timeout(
        Duration::from_secs(12),
        loopback_datagram_mirror_and_native_stream_probes_cover_paths_inner(),
    )
    .await
    .expect("bounded loopback");
}

async fn loopback_datagram_mirror_and_native_stream_probes_cover_paths_inner() {
    use tokio::io::AsyncReadExt;

    let owner_id = u64::MAX - 44;
    let session = start_loopback_session(owner_id).await;
    let id = session.id.clone();
    let conn = &session.conn;

    // Datagram mirror: hits live session + reports unknown target as E_SESSION_CLOSED.
    let outcome = send_datagram_mirror_for_owner(
        crate::session_registry::for_tests(),
        owner_id,
        &[id.clone(), "missing-session".to_string()],
        b"mirror-ping",
        &session.metrics,
    );
    assert_eq!(outcome.sent, 1);
    assert_eq!(outcome.failed, vec![1]);
    assert_eq!(outcome.codes, vec![1]);
    let mirrored = tokio::time::timeout(Duration::from_secs(5), conn.receive_datagram())
        .await
        .expect("mirror timeout")
        .expect("mirror payload");
    assert_eq!(mirrored.as_ref(), b"mirror-ping");

    // Bidi probe: unknown session returns Ok(false); live session echoes probe payload.
    assert!(
        !handle_bidi_probe_for_session(crate::session_registry::for_tests(), "missing-session")
            .await
            .unwrap()
    );
    let (mut bi_tx, mut bi_rx) = conn.open_bi().await.expect("open bi").await.expect("bi");
    bi_tx.write_all(b"probe:bidi-echo:ok").await.expect("write");
    bi_tx.finish().await.expect("finish");
    assert!(
        handle_bidi_probe_for_session(crate::session_registry::for_tests(), &id)
            .await
            .unwrap()
    );
    let mut echoed = Vec::new();
    tokio::time::timeout(Duration::from_secs(5), bi_rx.read_to_end(&mut echoed))
        .await
        .expect("bidi echo timeout")
        .expect("read echo");
    assert_eq!(echoed, b"probe:bidi-echo:ok");

    // Force a partial header while the handler owns the receive half.
    // A single chunk is not a complete probe, and disposing before FIN
    // can stop the peer's still-active send.
    let (mut tx, mut rx) = conn.open_bi().await.unwrap().await.unwrap();
    tx.write_all(b"probe:").await.unwrap();
    let handler = handle_bidi_probe_for_session(crate::session_registry::for_tests(), &id);
    tokio::pin!(handler);
    assert!(
        tokio::time::timeout(Duration::from_millis(100), &mut handler)
            .await
            .is_err(),
        "probe resolved before header and FIN"
    );
    tx.write_all(b"bidi-echo:split").await.unwrap();
    assert!(
        tokio::time::timeout(Duration::from_millis(100), &mut handler)
            .await
            .is_err(),
        "complete bidi echo returned before FIN"
    );
    tx.finish().await.unwrap();
    assert!(
        tokio::time::timeout(Duration::from_secs(5), &mut handler)
            .await
            .unwrap()
            .unwrap()
    );
    let mut echoed = Vec::new();
    tokio::time::timeout(Duration::from_secs(5), rx.read_to_end(&mut echoed))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(echoed, b"probe:bidi-echo:split");

    // Uni probe: unknown -> 0; echo prefix -> 2; non-echo -> 1; empty -> 1.
    assert_eq!(
        handle_uni_probe_for_session(crate::session_registry::for_tests(), "missing-session")
            .await
            .unwrap(),
        0
    );
    let mut u_echo = conn.open_uni().await.expect("open uni").await.expect("uni");
    u_echo.write_all(b"probe:uni-echo:ok").await.expect("write");
    u_echo.finish().await.expect("finish");
    assert_eq!(
        handle_uni_probe_for_session(crate::session_registry::for_tests(), &id)
            .await
            .unwrap(),
        2
    );
    let response = tokio::time::timeout(Duration::from_secs(5), async {
        let mut stream = conn.accept_uni().await.expect("uni echo stream");
        let mut response = Vec::new();
        stream.read_to_end(&mut response).await.expect("uni echo");
        response
    })
    .await
    .expect("uni echo timeout");
    assert_eq!(response, b"probe:uni-echo:ok");

    let mut u_plain = conn.open_uni().await.expect("open uni").await.expect("uni");
    u_plain.write_all(b"plain").await.expect("write");
    u_plain.finish().await.expect("finish");
    assert_eq!(
        handle_uni_probe_for_session(crate::session_registry::for_tests(), &id)
            .await
            .unwrap(),
        1
    );

    let mut u_empty = conn.open_uni().await.expect("open uni").await.expect("uni");
    u_empty.finish().await.expect("finish");
    assert_eq!(
        handle_uni_probe_for_session(crate::session_registry::for_tests(), &id)
            .await
            .unwrap(),
        1
    );

    // A reply to a plain or empty probe must not precede the next echo.
    let mut sentinel = conn.open_uni().await.unwrap().await.unwrap();
    sentinel
        .write_all(b"probe:uni-echo:sentinel")
        .await
        .unwrap();
    sentinel.finish().await.unwrap();
    assert_eq!(
        handle_uni_probe_for_session(crate::session_registry::for_tests(), &id)
            .await
            .unwrap(),
        2
    );
    let mut next = conn.accept_uni().await.unwrap();
    let mut payload = Vec::new();
    next.read_to_end(&mut payload).await.unwrap();
    assert_eq!(
        payload, b"probe:uni-echo:sentinel",
        "unexpected response to non-echo uni probe"
    );

    crate::session_registry::for_tests().close_session(&id, 0, "done");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_mirror_target_with_a_send_waiting_reports_would_block_and_takes_nothing() {
    tokio::time::timeout(
        Duration::from_secs(12),
        a_mirror_target_with_a_send_waiting_reports_would_block_and_takes_nothing_inner(),
    )
    .await
    .expect("bounded loopback");
}

async fn a_mirror_target_with_a_send_waiting_reports_would_block_and_takes_nothing_inner() {
    let owner_id = u64::MAX - 45;
    let session = start_loopback_session(owner_id).await;
    let id = session.id.clone();
    let session_registry::DatagramSendState {
        session_metrics: sm,
        ..
    } = crate::session_registry::for_tests()
        .get_datagram_send_state_for_owner(&id, owner_id)
        .expect("live session");
    // A send waiting in the session's line: the budget is free, yet the
    // mirror must not go ahead of it.
    let waiting = crate::session_registry::SendLinePlace::join(&sm);
    let outcome = send_datagram_mirror_for_owner(
        crate::session_registry::for_tests(),
        owner_id,
        std::slice::from_ref(&id),
        b"mirror",
        &session.metrics,
    );
    assert_eq!(outcome.sent, 0);
    assert_eq!(outcome.failed, vec![0]);
    assert_eq!(outcome.codes, vec![3]);
    assert_eq!(
        sm.datagrams_out.load(Ordering::Acquire),
        0,
        "blocked mirror charged a delivery"
    );
    assert_eq!(session.metrics.datagrams_out.load(Ordering::Acquire), 0);
    drop(waiting);
    let outcome = send_datagram_mirror_for_owner(
        crate::session_registry::for_tests(),
        owner_id,
        std::slice::from_ref(&id),
        b"admitted",
        &session.metrics,
    );
    assert_eq!(outcome.sent, 1, "with nobody waiting the target takes it");
    assert!(outcome.failed.is_empty());
    assert!(outcome.codes.is_empty());
    assert_eq!(
        sm.datagrams_out.load(Ordering::Acquire),
        1,
        "accepted mirror session count"
    );
    assert_eq!(session.metrics.datagrams_out.load(Ordering::Acquire), 1);
    let received = session
        .conn
        .receive_datagram()
        .await
        .expect("admitted mirror payload");
    assert_eq!(received.as_ref(), b"admitted");
    crate::session_registry::for_tests().close_session(&session.id, 0, "done");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_batch_takes_its_place_in_line_at_the_call_and_sends_from_the_front() {
    tokio::time::timeout(
        Duration::from_secs(12),
        a_batch_takes_its_place_in_line_at_the_call_and_sends_from_the_front_inner(),
    )
    .await
    .expect("bounded loopback");
}

async fn a_batch_takes_its_place_in_line_at_the_call_and_sends_from_the_front_inner() {
    use crate::datagram_batch::PreparedBatch;
    let owner_id = u64::MAX - 46;
    let session = start_loopback_session(owner_id).await;
    let id = session.id.clone();
    assert!(
        matches!(
            begin_datagram_batch(
                crate::session_registry::for_tests(),
                "missing-batch-place",
                16
            ),
            Ok(None)
        ),
        "a missing session has no line to join"
    );
    let place = begin_datagram_batch(crate::session_registry::for_tests(), &id, 16)
        .expect("admitted")
        .expect("live session");
    assert!(place.is_front(), "nobody waits ahead of it");
    // A send made after the batch's place was taken goes behind it.
    assert_eq!(
        try_send_datagram_for_session(crate::session_registry::for_tests(), &id, b"later"),
        Err(SendRefusal::WouldBlock)
    );
    let result = send_datagram_batch_for_session(
        crate::session_registry::for_tests(),
        &id,
        PreparedBatch {
            items: vec![vec![1u8; 8], vec![2u8; 8]],
            truncated: None,
        },
        0,
        Some(place),
    )
    .await;
    assert_eq!((result.sent, result.code.as_deref()), (2, None));
    let state = crate::session_registry::for_tests()
        .get_datagram_send_state(&id)
        .expect("live session");
    assert_eq!(
        state
            .session_metrics
            .datagram_bytes_waiting
            .load(Ordering::Acquire),
        0,
        "a sent batch leaves nothing charged"
    );
    assert_eq!(
        try_send_datagram_for_session(crate::session_registry::for_tests(), &id, b"later"),
        Ok(())
    );
    assert_eq!(session.metrics.datagrams_out.load(Ordering::Acquire), 3);
    crate::session_registry::for_tests().close_session(&id, 0, "done");
}

#[test]
fn uni_send_dispose_and_drop_release_exactly_one_live_handle() {
    if std::env::var_os("WT_TEST_DIAGNOSTIC_CHILD").is_none() {
        crate::test_support::diagnostic_child(false);
        return;
    }
    use crate::client_stream::{LIVE_UNI_SEND_HANDLES, UniSendStream};
    let (tx, _rx) = tokio::sync::mpsc::channel(1);
    let before = LIVE_UNI_SEND_HANDLES.load(Ordering::Relaxed);
    let handle = UniSendStream::new_with_budget(tx, None);
    assert_eq!(LIVE_UNI_SEND_HANDLES.load(Ordering::Relaxed), before + 1);
    handle.dispose();
    assert_eq!(LIVE_UNI_SEND_HANDLES.load(Ordering::Relaxed), before);
    handle.dispose();
    drop(handle);
    assert_eq!(LIVE_UNI_SEND_HANDLES.load(Ordering::Relaxed), before);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn abandoned_stream_creation_reports_one_delivery_failure_per_kind() {
    if std::env::var_os("WT_TEST_DIAGNOSTIC_CHILD").is_none() {
        let stderr = crate::test_support::diagnostic_child(false);
        for kind in ["bidi", "uni"] {
            let msg =
                format!("webtransport-native: create_{kind} response channel delivery failed");
            assert_eq!(
                stderr.lines().filter(|line| *line == msg).count(),
                2,
                "{stderr}"
            );
        }
        return;
    }
    for cap in [0, 4] {
        let limits = crate::limits::Limits {
            max_streams_per_session_bidi: cap,
            max_streams_per_session_uni: cap,
            ..Default::default()
        };
        let session = start_loopback_session_with(unique_registry_owner(), &limits).await;
        let session_registry::SessionHandles {
            create_bi_tx: bidi,
            create_uni_tx: uni,
            ..
        } = crate::session_registry::for_tests()
            .get(&session.id)
            .unwrap();
        let before = crate::CHANNEL_DELIVERY_FAILURE_COUNT.load(Ordering::Relaxed);
        let bidi_before =
            crate::runtime_events::CREATE_BIDI_RESPONSE_COMPLETIONS.load(Ordering::Acquire);
        let uni_before =
            crate::runtime_events::CREATE_UNI_RESPONSE_COMPLETIONS.load(Ordering::Acquire);
        let (tx, rx) = tokio::sync::oneshot::channel();
        drop(rx);
        bidi.try_send(session_registry::CreateRequest {
            reply: tx,
            attempt: session_registry::OpenAttempt::First,
        })
        .expect("bidi request");
        let (tx, rx) = tokio::sync::oneshot::channel();
        drop(rx);
        uni.try_send(session_registry::CreateRequest {
            reply: tx,
            attempt: session_registry::OpenAttempt::First,
        })
        .expect("uni request");
        tokio::time::timeout(Duration::from_secs(3), async {
            // The per-kind counters publish with Release only after each
            // eprintln returns; only the parent checks the stderr bytes.
            while crate::CHANNEL_DELIVERY_FAILURE_COUNT.load(Ordering::Relaxed) < before + 2
                || crate::runtime_events::CREATE_BIDI_RESPONSE_COMPLETIONS.load(Ordering::Acquire)
                    == bidi_before
                || crate::runtime_events::CREATE_UNI_RESPONSE_COMPLETIONS.load(Ordering::Acquire)
                    == uni_before
            {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("both response channels report abandonment");
        assert_eq!(
            crate::runtime_events::CREATE_BIDI_RESPONSE_COMPLETIONS.load(Ordering::Acquire)
                - bidi_before,
            1,
            "create_bidi completion overshoot at cap {cap}"
        );
        assert_eq!(
            crate::runtime_events::CREATE_UNI_RESPONSE_COMPLETIONS.load(Ordering::Acquire)
                - uni_before,
            1,
            "create_uni completion overshoot at cap {cap}"
        );
        assert_eq!(
            session.metrics.limit_exceeded_count.load(Ordering::Relaxed),
            if cap == 0 { 2 } else { 0 }
        );
        crate::session_registry::for_tests().close_session(&session.id, 0, "done");
    }
}

struct DelayedDiscard {
    delay_ms: u64,
    dropped: Arc<AtomicUsize>,
}

impl Drop for DelayedDiscard {
    fn drop(&mut self) {
        self.dropped.fetch_add(1, Ordering::SeqCst);
    }
}

impl DiscardableStream for DelayedDiscard {
    async fn discard_stream(
        &mut self,
        _scratch: &mut [u8],
    ) -> std::result::Result<(), DiscardFault> {
        tokio::time::sleep(Duration::from_millis(self.delay_ms)).await;
        Ok(())
    }
}

#[tokio::test(start_paused = true)]
async fn queued_drain_applies_one_deadline_to_in_progress_streams() {
    // The first stream consumes ten of the thirty milliseconds. During the
    // second stream, cover both sides of the remaining twenty and a tie.
    for (second_ms, limit, elapsed_ms, complete) in [
        (19, Some(30), 29, true),
        (80, Some(30), 30, false),
        (20, Some(30), 30, false),
        (21, Some(30), 30, false),
        (80, None, 90, true),
    ] {
        let dropped = Arc::new(AtomicUsize::new(0));
        let (tx, mut rx) = tokio::sync::mpsc::channel(2);
        for delay_ms in [10, second_ms] {
            tx.try_send(Box::new(DelayedDiscard {
                delay_ms,
                dropped: dropped.clone(),
            }))
            .expect("queue two finite drains");
        }
        drop(tx);
        let sink = FakeDiscardSink::default();
        let mut outcome = StreamDiscardOutcome::default();
        let start = Instant::now();
        let done = tokio::time::timeout(
            Duration::from_millis(150),
            drain_queued_discard_streams(
                &mut rx,
                &sink,
                limit.map(|ms| start + Duration::from_millis(ms)),
                &mut outcome,
            ),
        )
        .await
        .expect("bounded queued drain");
        assert_eq!(
            start.elapsed(),
            Duration::from_millis(elapsed_ms),
            "queued stream exceeded caller deadline: {second_ms}"
        );
        assert_eq!(done, complete);
        assert_eq!(outcome.timed_out, !complete);
        assert_eq!(
            sink.completed(),
            if complete { 2 } else { 1 },
            "expired stream must not count: {second_ms}"
        );
        assert_eq!(outcome.errored, 0);
        assert_eq!(outcome.first_failure, None);
        assert_eq!(dropped.load(Ordering::SeqCst), 2, "both handles released");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn queued_real_stream_drain_returns_before_a_late_peer_fin() {
    tokio::time::timeout(Duration::from_secs(8), async {
        let session = start_loopback_session(unique_registry_owner()).await;
        let session_registry::StreamAcceptState { uni_rx: queued, .. } =
            crate::session_registry::for_tests()
                .get_stream_accept_state(&session.id)
                .unwrap();
        let mut complete = session.conn.open_uni().await.unwrap().await.unwrap();
        complete.write_all(b"first").await.unwrap();
        complete.finish().await.unwrap();
        while queued.lock().await.len() != 1 {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        let mut slow = session.conn.open_uni().await.unwrap().await.unwrap();
        slow.write_all(b"second").await.unwrap();
        while queued.lock().await.len() != 2 {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        let result = tokio::time::timeout(
            Duration::from_secs(2),
            discard_uni_streams_for_session(
                crate::session_registry::for_tests(),
                &session.id,
                Some(Duration::from_millis(100)),
            ),
        )
        .await
        .expect("queued stream must respect deadline without peer FIN")
        .expect("discard");
        assert_eq!(result, Some(1), "only the completed stream counts");
        assert!(queued.try_lock().expect("queue guard released").is_empty());
        assert_eq!(session.metrics.streams_active.load(Ordering::Acquire), 0);
        drop(slow);
        crate::session_registry::for_tests().close_session(&session.id, 0, "done");
    })
    .await
    .expect("bounded real queued drain");
}

#[tokio::test(start_paused = true)]
async fn direct_reset_count_includes_every_failure() {
    let sink = session_registry::StreamDiscardState::for_test();
    let permits = Arc::new(tokio::sync::Semaphore::new(1));
    for result in [Err(RESET), Ok(()), Err(RESET)] {
        tokio::time::timeout(
            Duration::from_secs(2),
            crate::server_accept::run_bounded_discard(
                permits.clone(),
                sink.clone(),
                Duration::from_secs(1),
                async move { result },
            ),
        )
        .await
        .unwrap();
    }
    let mut outcome = StreamDiscardOutcome::default();
    tokio::time::timeout(
        Duration::from_secs(1),
        wait_for_stream_discard(
            &sink,
            Some(Instant::now() + Duration::from_millis(5)),
            &mut outcome,
        ),
    )
    .await
    .unwrap();
    assert_eq!(outcome.completed, 1);
    assert_eq!(outcome.first_failure, Some(RESET));
    assert_eq!(outcome.errored, 2, "both direct reset errors");
}

#[tokio::test(start_paused = true)]
async fn direct_first_error_precedes_queued_closure() {
    let sink = session_registry::StreamDiscardState::for_test();
    sink.record_direct(Err(RESET));
    let mut rx = queued_streams(vec![Err(CLOSED)]);
    let mut outcome = StreamDiscardOutcome::default();
    let keep = tokio::time::timeout(
        Duration::from_secs(1),
        drain_queued_discard_streams(
            &mut rx,
            &sink,
            Some(Instant::now() + Duration::from_millis(30)),
            &mut outcome,
        ),
    )
    .await
    .unwrap();
    assert!(!keep);
    assert_eq!(
        outcome.errored, 2,
        "count direct and queued failures once each"
    );
    assert_eq!(
        outcome.first_failure,
        Some(RESET),
        "direct diagnostic preceded queued"
    );
}

#[tokio::test(start_paused = true)]
async fn capacity_rechecks_after_registering_for_wake() {
    let notify = Arc::new(Notify::new());
    let mut full = true;
    let start = Instant::now();
    let result = tokio::time::timeout(
        Duration::from_secs(1),
        wait_stream_kind_capacity_with_timeout(
            40,
            crate::client_stream::StreamKind::Bidi,
            &mut || {
                let captured = full;
                if full {
                    // The final slot holder exits after the counters are read but
                    // before the snapshot can be used to register the waiter.
                    full = false;
                    notify.notify_waiters();
                }
                Some(StreamCapacityView {
                    global_active: 1,
                    max_global: 2,
                    bidi_active: u64::from(captured),
                    uni_active: 0,
                    max_bidi: 1,
                    max_uni: 0,
                    global_notify: Arc::new(Notify::new()),
                    notify: Arc::clone(&notify),
                })
            },
        ),
    )
    .await
    .unwrap();
    assert!(
        result.is_ok(),
        "release between snapshot and registration was lost: {result:?}"
    );
    assert_eq!(start.elapsed(), Duration::ZERO);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn another_session_releases_the_global_stream_slot() {
    use crate::SessionEvent;
    use crate::client::insecure_loopback_client_config;
    use std::future::{Future, poll_fn};
    use std::task::Poll;
    tokio::time::timeout(Duration::from_secs(8), async {
        let (tx, mut rx) = tokio::sync::mpsc::channel(8);
        let limits = crate::limits::Limits {
            max_streams_global: 1,
            max_streams_per_session_uni: 1,
            max_streams_per_session_bidi: 1,
            ..Default::default()
        };
        let (metrics, _shutdown, port) =
            start_loopback_server(unique_registry_owner(), &limits, tx);
        let endpoint =
            wtransport::Endpoint::client(insecure_loopback_client_config().unwrap()).unwrap();
        let url = format!("https://127.0.0.1:{port}/");
        let _conn_a = endpoint.connect(url.as_str()).await.unwrap();
        let SessionEvent::Accepted(a) = rx.recv().await.unwrap() else {
            panic!("first accept")
        };
        let _conn_b = endpoint.connect(url.as_str()).await.unwrap();
        let SessionEvent::Accepted(b) = rx.recv().await.unwrap() else {
            panic!("second accept")
        };
        assert_ne!(a.id, b.id);
        let first = create_uni_stream_for_session(
            crate::session_registry::for_tests(),
            &a.id,
            crate::session_registry::OpenAttempt::First,
        )
        .await
        .unwrap();
        assert_eq!(metrics.streams_active.load(Ordering::Acquire), 1);
        let refused = create_bidi_stream_for_session(
            crate::session_registry::for_tests(),
            &b.id,
            crate::session_registry::OpenAttempt::First,
        )
        .await
        .err()
        .expect("global cap must refuse second stream");
        assert_eq!(refused.to_string(), "E_LIMIT_EXCEEDED");
        let mut wait = std::pin::pin!(wait_session_stream_capacity(
            crate::session_registry::for_tests(),
            Arc::from(b.id.as_str()),
            500,
            crate::client_stream::StreamKind::Bidi
        ));
        poll_fn(|cx| {
            assert!(
                wait.as_mut().poll(cx).is_pending(),
                "global cap must park second session"
            );
            Poll::Ready(())
        })
        .await;
        first.dispose();
        drop(first);
        let result = wait.await;
        assert_eq!(metrics.streams_active.load(Ordering::Acquire), 0);
        assert!(
            result.is_ok(),
            "other session freed the global slot: {result:?}"
        );
        let second = create_bidi_stream_for_session(
            crate::session_registry::for_tests(),
            &b.id,
            crate::session_registry::OpenAttempt::First,
        )
        .await
        .unwrap();
        assert_eq!(metrics.streams_active.load(Ordering::Acquire), 1);
        second.dispose();
        drop(second);
        crate::session_registry::for_tests().close_session(&a.id, 0, "done");
        crate::session_registry::for_tests().close_session(&b.id, 0, "done");
    })
    .await
    .expect("bounded two-session capacity test");
}

#[test]
fn rolled_back_global_stream_slot_wakes_other_sessions() {
    use std::future::Future;
    use std::task::{Context, Waker};
    let metrics = crate::server_metrics::ServerMetrics::default();
    let session = AtomicU64::new(1);
    let mut waiter = std::pin::pin!(metrics.stream_capacity_notify.notified());
    let mut cx = Context::from_waker(Waker::noop());
    assert!(waiter.as_mut().poll(&mut cx).is_pending());
    assert!(!metrics.try_admit_stream_with_session(&session, 0, 1));
    assert!(
        waiter.as_mut().poll(&mut cx).is_pending(),
        "no reservation to return"
    );
    assert!(!metrics.try_admit_stream_with_session(&session, 2, 1));
    assert_eq!(session.load(Ordering::Acquire), 1);
    assert_eq!(metrics.streams_active.load(Ordering::Acquire), 0);
    assert!(
        waiter.as_mut().poll(&mut cx).is_ready(),
        "global stream reservation rollback must wake waiters"
    );
}

#[tokio::test]
async fn parked_datagram_reader_shares_the_discard_deadline() {
    use std::future::{Future, poll_fn};
    use std::task::Poll;
    let session = tokio::time::timeout(
        Duration::from_secs(8),
        start_loopback_session(unique_registry_owner()),
    )
    .await
    .expect("bounded setup");
    let session_registry::DatagramReadState { rx, .. } = crate::session_registry::for_tests()
        .get_datagram_read_state(&session.id)
        .unwrap();
    tokio::time::pause();
    let mut read = std::pin::pin!(read_datagram_for_session(
        crate::session_registry::for_tests(),
        &session.id
    ));
    poll_fn(|cx| {
        assert!(read.as_mut().poll(cx).is_pending());
        Poll::Ready(())
    })
    .await;
    assert!(rx.try_lock().is_err());
    let start = Instant::now();
    let (single, bulk) = tokio::join!(
        tokio::time::timeout(
            Duration::from_millis(150),
            discard_datagram_for_session(
                crate::session_registry::for_tests(),
                &session.id,
                Some(Duration::from_millis(30))
            )
        ),
        tokio::time::timeout(
            Duration::from_millis(150),
            discard_datagrams_for_session(
                crate::session_registry::for_tests(),
                &session.id,
                Some(Duration::from_millis(30))
            )
        )
    );
    // Pausing after real QUIC setup leaves a fractional timer-wheel tick.
    // Tokio rounds sleep deadlines up to the next millisecond.
    let elapsed = start.elapsed();
    crate::session_registry::for_tests().remove(&session.id);
    assert!(
        tokio::time::timeout(Duration::from_millis(50), read)
            .await
            .unwrap()
            .unwrap()
            .is_none()
    );
    assert!(
        (Duration::from_millis(30)..=Duration::from_millis(31)).contains(&elapsed),
        "discard remained behind parked reader: {single:?} {bulk:?}"
    );
    assert_eq!(single.unwrap().unwrap(), Some(false));
    assert_eq!(bulk.unwrap().unwrap(), Some(0));
    assert!(rx.try_lock().is_ok());
}

#[tokio::test]
async fn partial_lock_delay_does_not_restart_the_datagram_deadline() {
    let session = tokio::time::timeout(
        Duration::from_secs(8),
        start_loopback_session(unique_registry_owner()),
    )
    .await
    .expect("bounded setup");
    let session_registry::DatagramReadState { rx, .. } = crate::session_registry::for_tests()
        .get_datagram_read_state(&session.id)
        .unwrap();
    tokio::time::pause();
    let held = rx.try_lock().unwrap();
    let start = Instant::now();
    let (single, ()) = tokio::join!(
        tokio::time::timeout(
            Duration::from_millis(150),
            discard_datagram_for_session(
                crate::session_registry::for_tests(),
                &session.id,
                Some(Duration::from_millis(30))
            )
        ),
        async move {
            tokio::time::sleep(Duration::from_millis(18)).await;
            drop(held)
        }
    );
    let single_elapsed = start.elapsed();
    let held = rx.try_lock().unwrap();
    let start = Instant::now();
    let (bulk, ()) = tokio::join!(
        tokio::time::timeout(
            Duration::from_millis(150),
            discard_datagrams_for_session(
                crate::session_registry::for_tests(),
                &session.id,
                Some(Duration::from_millis(30))
            )
        ),
        async move {
            tokio::time::sleep(Duration::from_millis(18)).await;
            drop(held)
        }
    );
    let bulk_elapsed = start.elapsed();
    crate::session_registry::for_tests().remove(&session.id);
    assert_eq!(single.unwrap().unwrap(), Some(false));
    assert_eq!(bulk.unwrap().unwrap(), Some(0));
    assert!(
        (Duration::from_millis(30)..=Duration::from_millis(31)).contains(&single_elapsed),
        "single discard restarted its deadline, bulk elapsed {bulk_elapsed:?}"
    );
    assert!(
        (Duration::from_millis(30)..=Duration::from_millis(31)).contains(&bulk_elapsed),
        "bulk discard restarted its deadline"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stream_open_retries_count_only_the_first_local_cap_refusal() {
    tokio::time::timeout(Duration::from_secs(8), async {
        let limits = crate::limits::Limits {
            max_streams_per_session_bidi: 0,
            max_streams_per_session_uni: 0,
            ..Default::default()
        };
        let session = start_loopback_session_with(unique_registry_owner(), &limits).await;
        for (retry, expected) in [(false, 1), (true, 1), (true, 1), (false, 2)] {
            let error = create_bidi_stream_for_session(
                crate::session_registry::for_tests(),
                &session.id,
                session_registry::OpenAttempt::after(retry),
            )
            .await
            .err()
            .expect("bidi cap remains enforced");
            assert_eq!(error.to_string(), "E_LIMIT_EXCEEDED");
            assert_eq!(
                session.metrics.limit_exceeded_count.load(Ordering::Acquire),
                expected,
                "bidi refusal accounting"
            );
        }
        for (retry, expected) in [(false, 3), (true, 3), (true, 3), (false, 4)] {
            let error = create_uni_stream_for_session(
                crate::session_registry::for_tests(),
                &session.id,
                session_registry::OpenAttempt::after(retry),
            )
            .await
            .err()
            .expect("uni cap remains enforced");
            assert_eq!(error.to_string(), "E_LIMIT_EXCEEDED");
            assert_eq!(
                session.metrics.limit_exceeded_count.load(Ordering::Acquire),
                expected,
                "uni refusal accounting"
            );
        }
        assert_eq!(session.metrics.streams_active.load(Ordering::Acquire), 0);
        crate::session_registry::for_tests().close_session(&session.id, 0, "done");
    })
    .await
    .expect("bounded retry accounting");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stream_accepts_share_session_close_even_when_queues_are_locked() {
    use std::future::{Future, poll_fn};
    use std::task::{Context, Poll, Wake, Waker};
    #[derive(Default)]
    struct ObservedWake(AtomicBool);
    impl Wake for ObservedWake {
        fn wake(self: Arc<Self>) {
            self.0.store(true, Ordering::Release);
        }
    }
    tokio::time::timeout(Duration::from_secs(8), async {
        let session = start_loopback_session(unique_registry_owner()).await;
        let session_registry::StreamAcceptState {
            bidi_rx: bidi,
            uni_rx: uni,
            ..
        } = crate::session_registry::for_tests()
            .get_stream_accept_state(&session.id)
            .unwrap();
        let metrics = crate::session_registry::for_tests()
            .get_session_metrics(&session.id)
            .unwrap();
        let mut first_bidi = std::pin::pin!(accept_bidi_stream_for_session(
            crate::session_registry::for_tests(),
            &session.id
        ));
        let mut first_uni = std::pin::pin!(accept_uni_stream_for_session(
            crate::session_registry::for_tests(),
            &session.id
        ));
        let mut next_bidi = std::pin::pin!(accept_bidi_stream_for_session(
            crate::session_registry::for_tests(),
            &session.id
        ));
        let mut next_uni = std::pin::pin!(accept_uni_stream_for_session(
            crate::session_registry::for_tests(),
            &session.id
        ));
        poll_fn(|_| {
            let wakes: [Arc<ObservedWake>; 4] = std::array::from_fn(|_| Arc::default());
            let wakers = wakes.clone().map(Waker::from);
            let mut cx = wakers.each_ref().map(Context::from_waker);
            assert!(first_bidi.as_mut().poll(&mut cx[0]).is_pending());
            assert!(first_uni.as_mut().poll(&mut cx[1]).is_pending());
            assert!(bidi.try_lock().is_err());
            assert!(uni.try_lock().is_err());
            assert!(next_bidi.as_mut().poll(&mut cx[2]).is_pending());
            assert!(next_uni.as_mut().poll(&mut cx[3]).is_pending());
            // The writer bridge can observe session loss before registry
            // removal or any channel sender disappearing.
            metrics.lifecycle.close();
            assert!(
                wakes[0].0.load(Ordering::Acquire),
                "bidi pull missed lifecycle wake"
            );
            assert!(
                wakes[1].0.load(Ordering::Acquire),
                "uni pull missed lifecycle wake"
            );
            assert!(
                wakes[2].0.load(Ordering::Acquire),
                "locked bidi pull missed lifecycle wake"
            );
            assert!(
                wakes[3].0.load(Ordering::Acquire),
                "locked uni pull missed lifecycle wake"
            );
            // The first pull still owns each queue until it is polled again.
            let b = next_bidi.as_mut().poll(&mut cx[2]);
            let u = next_uni.as_mut().poll(&mut cx[3]);
            assert!(
                matches!(first_bidi.as_mut().poll(&mut cx[0]), Poll::Ready(Ok(None))),
                "bidi pull missed session lifecycle close"
            );
            assert!(
                matches!(first_uni.as_mut().poll(&mut cx[1]), Poll::Ready(Ok(None))),
                "uni pull missed session lifecycle close"
            );
            assert!(
                matches!(b, Poll::Ready(Ok(None))),
                "bidi pull still behind locked queue"
            );
            assert!(
                matches!(u, Poll::Ready(Ok(None))),
                "uni pull still behind locked queue"
            );
            Poll::Ready(())
        })
        .await;
        assert!(bidi.try_lock().is_ok());
        assert!(uni.try_lock().is_ok());
        crate::session_registry::for_tests().remove(&session.id);
    })
    .await
    .expect("bounded paired accept closure");
}

#[tokio::test]
async fn late_datagrams_stay_queued_after_discard_deadline() {
    use std::{
        future::Future,
        task::{Context, Poll, Waker},
    };
    let server_id = unique_registry_owner();
    let session = tokio::time::timeout(Duration::from_secs(8), start_loopback_session(server_id))
        .await
        .expect("loopback setup");
    tokio::time::pause();
    let mut cx = Context::from_waker(Waker::noop());
    for (bulk, elapsed) in [
        (true, 29),
        (false, 29),
        (true, 30),
        (false, 30),
        (true, 31),
        (false, 31),
    ] {
        let id = format!("{}-late-{bulk}-{elapsed}", session.id);
        let session_registry::InsertedSession {
            dgram_tx: tx,
            session_metrics: sm,
            ..
        } = crate::session_registry::for_tests().insert(
            id.clone(),
            server_id,
            session.conn.clone(),
            Arc::clone(&session.metrics),
            crate::limits::Limits::default(),
            crate::session_registry::Arrival::Ordinary,
        );
        let enqueue = |tag: u8| {
            assert!(
                session
                    .metrics
                    .try_reserve_queued_bytes_with_session(&sm.queued_bytes, 1, 128, 128)
                    .is_ok()
            );
            tx.try_send(session_registry::DatagramSlot::new(
                vec![tag],
                Arc::clone(&sm),
                Arc::clone(&session.metrics),
                1,
            ))
            .unwrap()
        };
        let limit = Some(Duration::from_millis(30));
        if bulk {
            enqueue(1);
        }
        let mut drain = std::pin::pin!(async {
            if bulk {
                discard_datagrams_for_session(crate::session_registry::for_tests(), &id, limit)
                    .await
                    .unwrap()
            } else {
                discard_datagram_for_session(crate::session_registry::for_tests(), &id, limit)
                    .await
                    .unwrap()
                    .map(u64::from)
            }
        });
        assert!(drain.as_mut().poll(&mut cx).is_pending());
        assert_eq!(sm.queued_bytes.load(Ordering::Acquire), 0);
        tokio::time::advance(Duration::from_millis(elapsed)).await;
        enqueue(2);
        let mut actual = drain.as_mut().poll(&mut cx);
        let expired = elapsed >= 30;
        assert_eq!(
            sm.queued_bytes.load(Ordering::Acquire),
            u64::from(expired),
            "late datagram consumed bulk={bulk} elapsed={elapsed}"
        );
        if actual.is_pending() {
            // Tokio may round expiry to the next tick after loopback setup.
            tokio::time::advance(Duration::from_millis(2)).await;
            actual = drain.as_mut().poll(&mut cx);
        }
        assert_eq!(
            actual,
            Poll::Ready(Some(u64::from(bulk) + u64::from(!expired)))
        );
        assert_eq!(
            session.metrics.queued_bytes_global.load(Ordering::Acquire),
            u64::from(expired)
        );
        if expired {
            let item = tokio::time::timeout(
                Duration::from_secs(1),
                read_datagram_for_session(crate::session_registry::for_tests(), &id),
            )
            .await
            .unwrap()
            .unwrap()
            .unwrap();
            assert_eq!(item.as_ref(), &[2]);
        }
        assert_eq!(
            session.metrics.queued_bytes_global.load(Ordering::Acquire),
            0
        );
        crate::session_registry::for_tests().remove(&id);
    }
    crate::session_registry::for_tests().close_session(&session.id, 0, "done");
}

#[tokio::test]
async fn zero_discard_polls_ready_items_without_waiting() {
    let server_id = unique_registry_owner();
    let session = tokio::time::timeout(Duration::from_secs(8), start_loopback_session(server_id))
        .await
        .expect("loopback setup");
    let id = format!("{}-zero", session.id);
    let session_registry::InsertedSession {
        dgram_tx: tx,
        session_metrics: sm,
        ..
    } = crate::session_registry::for_tests().insert(
        id.clone(),
        server_id,
        session.conn.clone(),
        Arc::clone(&session.metrics),
        crate::limits::Limits::default(),
        crate::session_registry::Arrival::Ordinary,
    );
    let session_registry::DatagramReadState { rx, closed, .. } =
        crate::session_registry::for_tests()
            .get_datagram_read_state(&id)
            .unwrap();
    tokio::time::pause();
    let start = Instant::now();
    let limit = Some(Duration::ZERO);
    let single = || {
        tokio::time::timeout(
            Duration::from_millis(30),
            discard_datagram_for_session(crate::session_registry::for_tests(), &id, limit),
        )
    };
    let bulk = || {
        tokio::time::timeout(
            Duration::from_millis(30),
            discard_datagrams_for_session(crate::session_registry::for_tests(), &id, limit),
        )
    };
    assert_eq!(single().await.unwrap().unwrap(), Some(false));
    assert_eq!(bulk().await.unwrap().unwrap(), Some(0));
    let held = rx.try_lock().unwrap();
    for tag in 1..=3 {
        assert!(
            session
                .metrics
                .try_reserve_queued_bytes_with_session(&sm.queued_bytes, 1, 128, 128)
                .is_ok()
        );
        tx.try_send(session_registry::DatagramSlot::new(
            vec![tag],
            Arc::clone(&sm),
            Arc::clone(&session.metrics),
            1,
        ))
        .unwrap();
    }
    assert_eq!(bulk().await.unwrap().unwrap(), Some(0));
    drop(held);
    assert_eq!(single().await.unwrap().unwrap(), Some(true));
    assert_eq!(
        sm.queued_bytes.load(Ordering::Acquire),
        2,
        "zero single consumed wrong count"
    );
    assert_eq!(bulk().await.unwrap().unwrap(), Some(2));
    assert_eq!(
        session.metrics.queued_bytes_global.load(Ordering::Acquire),
        0
    );
    drop(tx);
    assert_eq!(single().await.unwrap().unwrap(), None);
    closed.store(true, Ordering::Release);
    assert_eq!(bulk().await.unwrap().unwrap(), None);
    assert_eq!(start.elapsed(), Duration::ZERO);
    crate::session_registry::for_tests().remove(&id);
    crate::session_registry::for_tests().close_session(&session.id, 0, "done");
}

#[tokio::test]
async fn stream_capacity_after_writer_observed_session_loss() {
    use std::{
        future::Future,
        task::{Context, Poll, Wake, Waker},
    };
    #[derive(Default)]
    struct Observed(AtomicBool);
    impl Wake for Observed {
        fn wake(self: Arc<Self>) {
            self.0.store(true, Ordering::Release);
        }
    }
    tokio::time::timeout(Duration::from_secs(8), async {
        let session = start_loopback_session_with(
            unique_registry_owner(),
            &crate::limits::Limits {
                max_streams_per_session_uni: 0,
                ..Default::default()
            },
        )
        .await;
        let id = session.id.as_str();
        let sm = crate::session_registry::for_tests()
            .get_session_metrics(id)
            .unwrap();
        wait_session_stream_capacity(
            crate::session_registry::for_tests(),
            Arc::from(id),
            50,
            crate::client_stream::StreamKind::Bidi,
        )
        .await
        .expect("live spare bidi capacity");
        let mut wait = std::pin::pin!(wait_session_stream_capacity(
            crate::session_registry::for_tests(),
            Arc::from(id),
            500,
            crate::client_stream::StreamKind::Uni
        ));
        let wake = Arc::new(Observed::default());
        let waker = Waker::from(wake.clone());
        let mut cx = Context::from_waker(&waker);
        assert!(wait.as_mut().poll(&mut cx).is_pending());
        assert!(!wake.0.load(Ordering::Acquire));
        sm.lifecycle.close();
        assert!(
            wake.0.load(Ordering::Acquire),
            "stream capacity missed lifecycle wake"
        );
        let Poll::Ready(Err(err)) = wait.as_mut().poll(&mut cx) else {
            panic!("closed uni capacity still waiting");
        };
        assert_eq!(err.to_string(), "E_SESSION_CLOSED");
        let err = wait_session_stream_capacity(
            crate::session_registry::for_tests(),
            Arc::from(id),
            50,
            crate::client_stream::StreamKind::Bidi,
        )
        .await
        .expect_err("closed session incorrectly reported spare capacity");
        assert_eq!(
            err.to_string(),
            "E_SESSION_CLOSED",
            "spare capacity after lifecycle close"
        );
        let err = create_bidi_stream_for_session(
            crate::session_registry::for_tests(),
            id,
            crate::session_registry::OpenAttempt::First,
        )
        .await
        .err()
        .expect("closed bidi admission");
        assert_eq!(err.to_string(), "E_SESSION_CLOSED");
        let err = create_uni_stream_for_session(
            crate::session_registry::for_tests(),
            id,
            crate::session_registry::OpenAttempt::First,
        )
        .await
        .err()
        .expect("closed uni admission");
        assert_eq!(err.to_string(), "E_SESSION_CLOSED");
        assert_eq!(
            session.metrics.limit_exceeded_count.load(Ordering::Acquire),
            0,
            "closed request attempted local admission"
        );
        assert_eq!(session.metrics.streams_active.load(Ordering::Acquire), 0);
        crate::session_registry::for_tests().close_session(id, 0, "done");
    })
    .await
    .expect("bounded capacity close");
}

#[tokio::test]
async fn stream_open_rechecks_session_after_receiving_a_created_handle() {
    use std::{
        future::Future,
        task::{Context, Waker},
    };
    tokio::time::timeout(Duration::from_secs(8), async {
        let owner = unique_registry_owner();
        let session = start_loopback_session(owner).await;
        let id = format!("{}-opening", session.id);
        let session_registry::InsertedSession {
            create_bi_rx: mut bidi,
            create_uni_rx: mut uni,
            session_metrics: sm,
            ..
        } = crate::session_registry::for_tests().insert(
            id.clone(),
            owner,
            session.conn.clone(),
            Arc::clone(&session.metrics),
            crate::limits::Limits::default(),
            crate::session_registry::Arrival::Ordinary,
        );
        let mut opening = std::pin::pin!(create_bidi_stream_for_session(
            crate::session_registry::for_tests(),
            &id,
            crate::session_registry::OpenAttempt::First
        ));
        let mut retry = std::pin::pin!(create_uni_stream_for_session(
            crate::session_registry::for_tests(),
            &id,
            crate::session_registry::OpenAttempt::AfterRefusal
        ));
        let mut cx = Context::from_waker(Waker::noop());
        assert!(opening.as_mut().poll(&mut cx).is_pending());
        assert!(retry.as_mut().poll(&mut cx).is_pending());
        let bidi_request = bidi.try_recv().expect("bidi request");
        let uni_request = uni.try_recv().expect("uni request");
        assert_eq!(bidi_request.attempt, session_registry::OpenAttempt::First);
        assert_eq!(
            uni_request.attempt,
            session_registry::OpenAttempt::AfterRefusal
        );
        let handle = create_bidi_stream_for_session(
            crate::session_registry::for_tests(),
            &session.id,
            crate::session_registry::OpenAttempt::First,
        )
        .await
        .unwrap();
        assert!(bidi_request.reply.send(Ok(handle)).is_ok());
        assert!(
            uni_request
                .reply
                .send(Err(WtError::exact("E_LIMIT_EXCEEDED")))
                .is_ok()
        );
        sm.lifecycle.close();
        let err = opening
            .await
            .err()
            .expect("stale handle escaped after close");
        assert_eq!(err.to_string(), "E_SESSION_CLOSED");
        let err = retry.await.err().expect("closed retry succeeded");
        assert_eq!(
            err.to_string(),
            "E_SESSION_CLOSED",
            "stale retry error after close"
        );
        assert_eq!(session.metrics.streams_active.load(Ordering::Acquire), 0);
        crate::session_registry::for_tests().remove(&id);
        crate::session_registry::for_tests().close_session(&session.id, 0, "done");
    })
    .await
    .expect("bounded request completion");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_accepted_stream_bridge_is_aborted_with_its_server() {
    tokio::time::timeout(Duration::from_secs(8), async {
        let owner = unique_registry_owner();
        let session = start_loopback_session(owner).await;
        let mut tx = session.conn.open_uni().await.unwrap().await.unwrap();
        tx.write_all(b"parked").await.unwrap();
        let handle =
            accept_uni_stream_for_session(crate::session_registry::for_tests(), &session.id)
                .await
                .unwrap()
                .expect("accepted uni stream");
        handle.start_read_bridge_for_test().await.unwrap();
        assert_eq!(
            crate::engine::for_tests().bridges.registered_for(owner),
            1,
            "the read bridge belongs to its server"
        );
        assert_eq!(crate::engine::for_tests().bridges.abort_owner(owner), 1);
        while crate::engine::for_tests().bridges.registered_for(owner) != 0 {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        drop(handle);
        crate::session_registry::for_tests().close_session(&session.id, 0, "done");
    })
    .await
    .expect("bounded bridge ownership");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_waiting_server_open_takes_a_freed_slot_or_ends_with_its_session() {
    use crate::session_registry::OpenAttempt;
    let limits = crate::limits::Limits {
        max_streams_per_session_bidi: 1,
        max_streams_per_session_uni: 1,
        ..crate::limits::Limits::default()
    };
    let session = start_loopback_session_with(unique_registry_owner(), &limits).await;
    let sessions = crate::session_registry::for_tests();
    let id: Arc<str> = session.id.as_str().into();
    let bidi = |ms| open_bidi_stream_within(sessions, Arc::clone(&id), ms, OpenAttempt::First);
    let uni = |ms| open_uni_stream_within(sessions, Arc::clone(&id), ms, OpenAttempt::First);

    let held = bidi(1_000).await.expect("within the cap");
    let refusals = || session.metrics.limit_exceeded_count.load(Ordering::Relaxed);
    let before = refusals();
    assert_eq!(
        bidi(20).await.err().expect("no slot").to_string(),
        "E_BACKPRESSURE_TIMEOUT: waitUntilAvailable timed out after 20ms"
    );
    assert_eq!(refusals() - before, 1, "one refusal per waiting open");
    let waiting = tokio::spawn(bidi(60_000));
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(!waiting.is_finished(), "the only slot is taken");
    held.dispose();
    drop(held);
    let within = Duration::from_secs(3);
    let opened = tokio::time::timeout(within, waiting).await;
    opened
        .expect("woken by the freed slot")
        .expect("no panic")
        .expect("the freed slot");

    let _held = uni(1_000).await.expect("within the cap");
    let waiting = tokio::spawn(uni(60_000));
    tokio::time::sleep(Duration::from_millis(50)).await;
    session.conn.close(0u32.into(), b"");
    let ended = tokio::time::timeout(within, waiting).await;
    assert_eq!(
        ended
            .expect("ended with the session")
            .expect("no panic")
            .err()
            .expect("session ended")
            .code,
        crate::error::WtCode::ESessionClosed
    );
}
