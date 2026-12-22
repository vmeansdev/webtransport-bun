//! The session send line: on plain counters (order, first-ready selection,
//! the step and the ask, and the tokio `Notify` behaviour it relies on), then
//! wired into the write path, where a test stands in for the write bridge.

use super::send_admission::{LinePlace, StreamRoom, StreamSendLine, Turn, ask, floor};
use super::send_budget::Tier;
use super::*;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use tokio::sync::Notify;

const STEP: u64 = 16 * 1024;
const CAP: u64 = 256 * 1024;

fn stream(queued: u64) -> StreamRoom {
    StreamRoom {
        queued: Arc::new(AtomicU64::new(queued)),
        cap: CAP,
        max_reservation: CAP,
    }
}

fn woken(place: &LinePlace<'_>) -> bool {
    poll_once(place.turn().notified()).is_some()
}

/// The ask `place` would reserve with if it is the first ready place.
fn attempt(place: &LinePlace<'_>) -> Option<u64> {
    match place.try_turn(|| u64::MAX, Ok::<u64, Tier>) {
        Turn::Granted(ask) => Some(ask),
        Turn::NotYours => None,
        Turn::Refused(tier) => panic!("refused by {tier:?}"),
    }
}

#[test]
fn only_the_first_place_that_joined_may_reserve() {
    let line = StreamSendLine::default();
    let a = line.join(stream(0), CAP);
    let b = line.join(stream(0), CAP);
    let c = line.join(stream(0), CAP);
    assert_eq!(line.len(), 3);
    assert!(attempt(&b).is_none());
    assert!(attempt(&c).is_none());
    assert!(attempt(&a).is_some());
    drop(a);
    assert!(attempt(&c).is_none());
    assert!(attempt(&b).is_some());
    drop(b);
    assert!(attempt(&c).is_some());
}

#[test]
fn a_place_whose_stream_is_full_is_skipped_and_keeps_its_ticket_r3() {
    let line = StreamSendLine::default();
    let full = stream(CAP);
    let a = line.join(full.clone(), CAP);
    let b = line.join(stream(0), CAP);
    assert!(attempt(&a).is_none(), "a has no room for a step");
    assert!(attempt(&b).is_some(), "b is the first ready place");
    full.queued.store(CAP - STEP, Ordering::SeqCst);
    assert!(attempt(&b).is_none(), "a is first again once it is ready");
    assert!(attempt(&a).is_some());
}

#[test]
fn a_place_not_first_wakes_the_first_ready_one_r9() {
    let line = StreamSendLine::default();
    let a = line.join(stream(0), CAP);
    let b = line.join(stream(0), CAP);
    assert!(woken(&a), "b's join woke a");
    assert!(!woken(&a));
    assert!(attempt(&b).is_none());
    assert!(woken(&a), "b's attempt passed the turn to a");
    assert!(!woken(&b));
}

#[test]
fn a_join_wakes_the_first_ready_place_but_not_itself_r8() {
    let line = StreamSendLine::default();
    let a = line.join(stream(0), CAP);
    assert!(!woken(&a), "a joiner that is first attempts anyway");
    let b = line.join(stream(0), CAP);
    assert!(woken(&a));
    assert!(!woken(&b));
}

#[test]
fn a_place_leaving_from_any_position_wakes_the_first_ready_one_r7() {
    for leaving in 0..3 {
        let line = StreamSendLine::default();
        let full = stream(CAP);
        let mut places = vec![
            line.join(full.clone(), CAP),
            line.join(stream(0), CAP),
            line.join(stream(0), CAP),
        ];
        places.iter().for_each(|place| while woken(place) {});
        let gone = places.remove(leaving);
        drop(gone);
        assert_eq!(line.len(), 2);
        let first_ready = if leaving == 0 { 0 } else { 1 };
        let first_ready = &places[first_ready];
        assert!(woken(first_ready), "leaving from {leaving}");
        assert!(attempt(first_ready).is_some());
    }
}

#[test]
fn a_release_wakes_the_first_ready_place_only_while_someone_waits() {
    let line = StreamSendLine::default();
    line.wake();
    let full = stream(CAP);
    let a = line.join(full.clone(), CAP);
    let b = line.join(stream(0), CAP);
    while woken(&b) {}
    line.wake();
    assert!(woken(&b), "a is not ready, so b is offered the bytes");
    assert!(!woken(&a));
    full.queued.store(0, Ordering::SeqCst);
    line.wake();
    assert!(woken(&a));
    drop((a, b));
    assert!(line.is_empty());
}

#[test]
fn the_step_is_16_kib_or_what_is_left_of_the_write() {
    assert_eq!(floor(CAP, CAP), STEP);
    assert_eq!(floor(1000, CAP), 1000);
    assert_eq!(
        floor(CAP, 4096),
        4096,
        "never above the largest reservation"
    );
}

#[test]
fn a_lone_place_asks_for_the_room_there_is_and_a_contended_one_for_a_step() {
    assert_eq!(ask(CAP, CAP, 100_000, u64::MAX, false), 100_000);
    assert_eq!(ask(CAP, CAP, 100_000, 40_000, false), 40_000);
    assert_eq!(ask(CAP, CAP, 100_000, 1000, false), STEP, "at least a step");
    assert_eq!(
        ask(50_000, CAP, CAP, CAP, false),
        50_000,
        "at most the rest"
    );
    assert_eq!(ask(CAP, 64_000, CAP, CAP, false), 64_000);
    assert_eq!(ask(CAP, CAP, CAP, CAP, true), STEP);
    assert_eq!(ask(1000, CAP, CAP, CAP, true), 1000);
}

#[test]
fn contended_counts_only_other_places_that_are_ready() {
    let line = StreamSendLine::default();
    let a = line.join(stream(0), CAP);
    let blocked = line.join(stream(CAP), CAP);
    assert_eq!(
        attempt(&a),
        Some(CAP),
        "a stream-full place behind does not contend"
    );
    let ready = line.join(stream(0), CAP);
    assert_eq!(attempt(&a), Some(STEP));
    drop((blocked, ready));
}

#[test]
fn the_ask_uses_the_shared_room_and_a_refusal_names_the_tier() {
    let line = StreamSendLine::default();
    let a = line.join(stream(0), CAP);
    let asked = AtomicU64::new(0);
    let turn = a.try_turn(
        || 20_000,
        |ask| {
            asked.store(ask, Ordering::SeqCst);
            Err::<(), _>(Tier::Session)
        },
    );
    assert!(matches!(turn, Turn::Refused(Tier::Session)));
    assert_eq!(asked.load(Ordering::SeqCst), 20_000);
}

#[test]
fn a_poisoned_line_still_admits_and_wakes() {
    let line = StreamSendLine::default();
    line.poison_for_tests();
    let a = line.join(stream(0), CAP);
    let b = line.join(stream(0), CAP);
    assert!(woken(&a));
    assert!(!woken(&b), "poison recovery must not wake the tail early");
    assert!(attempt(&a).is_some());
    assert!(!woken(&b), "grant alone cannot wake the tail");
    drop(a);
    assert!(woken(&b));
    drop(b);
    assert!(line.is_empty());
}

/// A wake that lands before the place waits is kept: the line wakes a place
/// between its attempt and its wait.
#[test]
fn notify_one_with_nobody_waiting_stores_one_permit() {
    let turn = Notify::new();
    turn.notify_one();
    turn.notify_one();
    assert!(poll_once(turn.notified()).is_some());
    assert!(poll_once(turn.notified()).is_none(), "one permit, not two");
}

/// A park creates a fresh `notified()` per round and may leave a round by
/// another branch (its session closing, a poll): a turn that reached the
/// dropped future must still reach the next one.
#[test]
fn a_dropped_notified_that_was_woken_passes_the_permit_on() {
    let turn = Notify::new();
    let mut first = Box::pin(turn.notified());
    assert!(
        poll_once(first.as_mut()).is_none(),
        "registered as a waiter"
    );
    turn.notify_one();
    drop(first);
    assert!(poll_once(turn.notified()).is_some());
}

/// `closing` and `ended` wake with `notify_waiters`, which stores no permit:
/// a park creates those futures before it reads the flags, and relies on a
/// future that was created but not yet polled seeing a later call.
#[test]
fn notify_waiters_reaches_a_future_created_before_it_and_no_later_one() {
    let ended = Notify::new();
    let early = ended.notified();
    ended.notify_waiters();
    assert!(poll_once(early).is_some());
    assert!(poll_once(ended.notified()).is_none());
}

// ----- the line wired into the write path ---------------------------------

use super::send_budget::SendChunk;
use std::time::Duration;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

/// The session's send half: one 32 KiB piece fits, a second waits.
const HALF: u64 = 32 * 1024;
const BOUND: Duration = Duration::from_secs(3);
const LONG_MS: u64 = 10_000;

struct Session {
    server: Arc<crate::server_metrics::ServerMetrics>,
    session: Arc<crate::session_registry::SessionMetrics>,
}

/// A send half whose bridge is the test: chunks wait in `rx` until the test
/// drops them, which gives their bytes back.
struct Half {
    handle: Arc<ClientUniSendHandle>,
    rx: mpsc::Receiver<StreamCmd>,
}

impl Session {
    fn new() -> Self {
        Self {
            server: Arc::default(),
            session: Arc::default(),
        }
    }

    fn budget(&self, timeout_ms: u64) -> StreamBudget {
        StreamBudget {
            server_metrics: Arc::clone(&self.server),
            session_metrics: Arc::clone(&self.session),
            stream_queued: Arc::new(AtomicU64::new(0)),
            max_global: 1 << 30,
            max_session: 2 * HALF,
            max_stream: 2 * HALF,
            capacity_notify: StreamBudget::new_notify(),
            direction: BudgetDirection::Receive,
            backpressure_timeout_ms: timeout_ms,
            client_log: None,
        }
    }

    fn half_with(&self, budget: StreamBudget) -> Half {
        let (tx, rx) = mpsc::channel(STREAM_CHANNEL_CAPACITY);
        Half {
            handle: Arc::new(ClientUniSendHandle::new_with_budget(tx, Some(budget))),
            rx,
        }
    }

    fn half(&self, timeout_ms: u64) -> Half {
        self.half_with(self.budget(timeout_ms))
    }

    fn line(&self) -> &StreamSendLine {
        &self.session.stream_send_line
    }

    /// Session and global send counters, which must agree.
    fn queued(&self) -> u64 {
        let session = self.session.queued_bytes_send.load(Ordering::SeqCst);
        let global = self.server.queued_bytes_global_send.load(Ordering::SeqCst);
        assert_eq!(session, global);
        session
    }

    async fn wait_len(&self, len: usize) {
        let deadline = tokio::time::Instant::now() + BOUND;
        while self.line().len() != len {
            assert!(
                tokio::time::Instant::now() < deadline,
                "the line never reached {len} (at {})",
                self.line().len()
            );
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    }
}

impl Half {
    fn write(&self, len: u64) -> JoinHandle<std::result::Result<(), String>> {
        let handle = Arc::clone(&self.handle);
        tokio::spawn(async move {
            handle
                .write_bytes(vec![7; len as usize])
                .await
                .map_err(|e| e.to_string())
        })
    }

    fn chunk(&mut self) -> SendChunk {
        match self.rx.try_recv() {
            Ok(StreamCmd::Data(chunk)) => chunk,
            Ok(_) => panic!("a control command where data was expected"),
            Err(e) => panic!("no chunk queued: {e:?}"),
        }
    }
}

async fn settled(
    write: JoinHandle<std::result::Result<(), String>>,
) -> std::result::Result<(), String> {
    tokio::time::timeout(BOUND, write)
        .await
        .expect("the write settles in time")
        .expect("write task")
}

/// Still waiting a while later.
async fn pending(write: &JoinHandle<std::result::Result<(), String>>) -> bool {
    tokio::time::sleep(Duration::from_millis(60)).await;
    !write.is_finished()
}

/// A write that cannot reserve at once, parked as the line's newest place.
async fn park(s: &Session, half: &Half, len: u64) -> JoinHandle<std::result::Result<(), String>> {
    let before = s.line().len();
    let write = half.write(len);
    s.wait_len(before + 1).await;
    write
}

/// Freed in steps that each fit one waiting write, the room goes to the
/// writes in the order they parked.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn parked_writes_are_admitted_in_the_order_they_parked() {
    const PIECE: u64 = 8 * 1024;
    let s = Session::new();
    let mut holder = s.half(LONG_MS);
    settled(holder.write(HALF))
        .await
        .expect("fills the session");
    let halves: Vec<Half> = (0..3).map(|_| s.half(LONG_MS)).collect();
    let mut writes = Vec::new();
    for half in &halves {
        writes.push(park(&s, half, PIECE).await);
    }
    let mut held = holder.chunk();
    for (i, write) in writes.into_iter().enumerate() {
        for (later, half) in halves.iter().enumerate().skip(i) {
            assert!(half.rx.is_empty(), "{later} went before {i}");
        }
        held.release_part(PIECE as usize);
        settled(write).await.expect("admitted in turn");
    }
    drop((held, halves));
    assert_eq!(s.line().len(), 0);
    assert_eq!(s.queued(), 0);
}

#[tokio::test(start_paused = true)]
async fn sub_step_stream_cap_makes_progress_and_restarts_the_deadline() {
    const SMALL: usize = 4096;
    let s = Session::new();
    let mut half = s.half_with(StreamBudget {
        max_stream: SMALL as u64,
        ..s.budget(100)
    });
    let writer = Arc::clone(&half.handle);
    let mut write = Box::pin(writer.write_bytes(vec![7; 4 * SMALL]));
    assert!(poll_once(&mut write).is_none());
    let mut held = half.chunk();
    assert_eq!(held.as_bytes().len(), SMALL);
    tokio::time::advance(Duration::from_millis(99)).await;
    held.release_part(SMALL - 1);
    assert!(poll_once(&mut write).is_none());
    assert!(half.rx.is_empty(), "temporary room must not shrink a step");
    assert_eq!(s.queued(), 1, "only unreleased byte stays charged");
    drop(held);
    assert!(poll_once(&mut write).is_none());
    assert!(
        !half.rx.is_empty(),
        "one full configured step must progress"
    );
    let second = half.chunk();
    assert_eq!(second.as_bytes().len(), SMALL);
    tokio::time::advance(Duration::from_millis(99)).await;
    assert!(
        poll_once(&mut write).is_none(),
        "progress restarts patience"
    );
    drop(second);
    assert!(poll_once(&mut write).is_none());
    let third = half.chunk();
    assert_eq!(third.as_bytes().len(), SMALL);
    tokio::time::advance(Duration::from_millis(100)).await;
    let err = poll_once(&mut write)
        .expect("stalled final step must settle")
        .unwrap_err();
    assert_eq!(err.to_string(), "E_BACKPRESSURE_TIMEOUT");
    drop(third);
    assert_eq!(s.queued(), 0);
    assert!(s.line().is_empty());
}

/// R1: while anyone waits, a fresh write that would fit joins the back.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_fresh_write_that_would_fit_joins_the_back_while_anyone_waits_r1() {
    let s = Session::new();
    let mut holder = s.half(LONG_MS);
    settled(holder.write(HALF - 4096)).await.expect("admitted");
    let first = s.half(LONG_MS);
    let parked = park(&s, &first, STEP).await;
    let fresh = s.half(LONG_MS);
    let late = fresh.write(4096);
    s.wait_len(2).await;
    assert!(pending(&late).await, "4 KiB fit, but someone was waiting");
    let mut held = holder.chunk();
    held.release_part((STEP - 4096) as usize);
    settled(parked)
        .await
        .expect("the first place is admitted first");
    assert!(pending(&late).await, "and took all the room");
    drop(held);
    settled(late).await.expect("then the fresh write");
}

/// R2: bytes that do not cover the first ready place's step stay its own:
/// a smaller write behind it that they would fit does not take them.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn freed_bytes_short_of_the_first_places_step_do_not_go_to_a_place_behind_r2() {
    let s = Session::new();
    let mut holder = s.half(LONG_MS);
    settled(holder.write(HALF)).await.expect("admitted");
    let mut first = s.half(LONG_MS);
    let first_write = park(&s, &first, HALF).await;
    let small = s.half(LONG_MS);
    let small_write = park(&s, &small, 1024).await;
    let mut held = holder.chunk();
    held.release_part((STEP / 2) as usize);
    assert!(pending(&small_write).await, "half a step went to nobody");
    assert!(first.rx.is_empty());
    held.release_part((STEP / 2) as usize);
    // Two writers were already waiting before this release. Observing
    // length two again cannot tell whether the first writer got its step.
    let admitted = match tokio::time::timeout(BOUND, first.rx.recv())
        .await
        .expect("first writer receives its step")
    {
        Some(StreamCmd::Data(chunk)) => chunk,
        _ => panic!("expected data from the first writer"),
    };
    assert_eq!(admitted.as_bytes().len(), STEP as usize);
    assert!(!small_write.is_finished());
    assert!(small.rx.is_empty());
    drop(held);
    settled(small_write).await.expect("admitted");
    // Retaining the admitted chunk until after close keeps the next
    // 16 KiB step blocked even after the 1 KiB small write was admitted.
    first.rx.close();
    drop(admitted);
    assert_eq!(
        settled(first_write).await,
        Err("E_STREAM_RESET".to_string())
    );
}

/// A place that leaves without being admitted gives the turn on, so the next
/// ready place takes bytes that were already free, long before its own
/// deadline and with no further release.
#[tokio::test(start_paused = true)]
async fn a_place_that_times_out_or_is_dropped_passes_the_turn_r7() {
    for dropped in [false, true] {
        let s = Session::new();
        let mut holder = s.half(LONG_MS);
        settled(holder.write(HALF)).await.expect("admitted");
        let leaver = s.half(300);
        let mut leaving = Box::pin(leaver.handle.write_bytes(vec![1; HALF as usize]));
        assert!(poll_once(&mut leaving).is_none());
        let next = s.half(LONG_MS);
        let mut next_write = Box::pin(next.handle.write_bytes(vec![2; (STEP / 2) as usize]));
        assert!(poll_once(&mut next_write).is_none());
        assert_eq!(s.line().len(), 2);
        let follower = Arc::clone(&s.line().inner().places[1].turn);
        let mut held = holder.chunk();
        held.release_part((STEP / 2) as usize);
        tokio::time::advance(Duration::from_millis(299)).await;
        assert!(poll_once(&mut leaving).is_none(), "must not expire early");
        use std::task::{Context, Wake, Waker};
        struct DepartureWake(AtomicU64);
        impl Wake for DepartureWake {
            fn wake(self: Arc<Self>) {
                self.0.fetch_add(1, Ordering::SeqCst);
            }
        }
        let wakes = Arc::new(DepartureWake(AtomicU64::new(0)));
        let waker = Waker::from(wakes.clone());
        assert!(
            std::future::Future::poll(next_write.as_mut(), &mut Context::from_waker(&waker))
                .is_pending(),
            "the leaver is still first"
        );
        assert_eq!(wakes.0.load(Ordering::SeqCst), 0);
        if dropped {
            drop(leaving);
        } else {
            tokio::time::advance(Duration::from_millis(1)).await;
            let err = poll_once(&mut leaving)
                .expect("expires at 300ms")
                .unwrap_err();
            assert_eq!(
                err.to_string(),
                "E_BACKPRESSURE_TIMEOUT",
                "exact parked write timeout"
            );
        }
        assert_eq!(s.line().len(), 1);
        assert!(
            Arc::ptr_eq(&s.line().inner().places[0].turn, &follower),
            "departure must keep the actual follower ticket"
        );
        assert!(
            wakes.0.load(Ordering::SeqCst) > 0,
            "departure must transfer the available credit immediately by waking the successor"
        );
        assert!(
            poll_once(&mut next_write)
                .expect("departure must transfer the available credit immediately")
                .is_ok()
        );
        assert_eq!(s.queued(), HALF);
        assert_eq!(s.line().len(), 0);
        drop(held);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_sessions_end_fails_every_parked_write_and_empties_the_line() {
    let s = Session::new();
    let mut holder = s.half(LONG_MS);
    settled(holder.write(HALF)).await.expect("admitted");
    let halves: Vec<Half> = (0..3).map(|_| s.half(LONG_MS)).collect();
    let mut writes = Vec::new();
    for half in &halves {
        writes.push(park(&s, half, HALF / 2).await);
    }
    s.session.lifecycle.close();
    for write in writes {
        assert_eq!(settled(write).await, Err("E_SESSION_CLOSED".to_string()));
    }
    assert_eq!(s.line().len(), 0);
    drop(holder.chunk());
    assert_eq!(s.queued(), 0);
}

/// One release that frees room for several waiting pieces admits them all:
/// each admitted place, leaving, wakes the next.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn one_large_release_admits_a_chain_of_parked_writes() {
    let s = Session::new();
    let mut holder = s.half(LONG_MS);
    settled(holder.write(HALF)).await.expect("admitted");
    let halves: Vec<Half> = (0..4).map(|_| s.half(LONG_MS)).collect();
    let mut writes = Vec::new();
    for half in &halves {
        writes.push(park(&s, half, HALF / 4).await);
    }
    drop(holder.chunk());
    for write in writes {
        settled(write).await.expect("admitted by the one release");
    }
    assert_eq!(s.line().len(), 0);
    assert_eq!(s.queued(), HALF);
}

/// The line lives in the session's metrics, which a client session and a
/// server session both carry; a server stream's budget comes from its
/// deferred config, a client stream's is built with the session's log.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn client_and_server_built_budgets_wait_in_the_line() {
    for server_built in [false, true] {
        let s = Session::new();
        let build = |timeout_ms| {
            if server_built {
                DeferredStreamBudgetConfig::new(
                    Arc::clone(&s.server),
                    Arc::clone(&s.session),
                    1 << 30,
                    2 * HALF,
                    2 * HALF,
                    timeout_ms,
                )
                .materialize()
            } else {
                let (tx, _rx) = mpsc::channel(8);
                let log = crate::client_log::ClientLogChannel::for_tests(tx, false);
                StreamBudget {
                    client_log: Some(log.for_session("client-1", "127.0.0.1", 4433)),
                    ..s.budget(timeout_ms)
                }
            }
        };
        let mut holder = s.half_with(build(LONG_MS));
        settled(holder.write(HALF)).await.expect("admitted");
        let parked = s.half_with(build(LONG_MS));
        let write = park(&s, &parked, HALF).await;
        drop(holder.chunk());
        settled(write).await.expect("admitted by the release");
    }
}

/// R10: a write whose fast path is refused joins the line rather than failing
/// or polling, and its join wakes the first ready place.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_refused_fast_path_joins_the_line_r10() {
    let s = Session::new();
    let mut holder = s.half(LONG_MS);
    settled(holder.write(HALF)).await.expect("admitted");
    assert_eq!(s.line().len(), 0);
    assert_eq!(
        s.line().issued_tickets(),
        0,
        "uncontended holder never joined"
    );
    let refused = s.half(LONG_MS);
    let write = refused.write(HALF);
    s.wait_len(1).await;
    assert_eq!(
        s.line().issued_tickets(),
        1,
        "refused request joined exactly once"
    );
    drop(holder.chunk());
    settled(write).await.expect("admitted once room frees");
}

// Exercise the interval after a successful reservation and before enqueue.
// The departing head synchronously notifies its successor. At that point the
// charge must be visible. The waker reads atomics only and never takes the line.
#[tokio::test(start_paused = true)]
async fn session_end_at_grant_refunds_before_enqueue() {
    use std::task::{Context, Wake, Waker};
    struct OnGrant {
        session: Arc<crate::session_registry::SessionMetrics>,
        observed: AtomicU64,
        close: bool,
    }
    impl Wake for OnGrant {
        fn wake(self: Arc<Self>) {
            self.observed.store(
                self.session.queued_bytes_send.load(Ordering::SeqCst),
                Ordering::SeqCst,
            );
            if self.close {
                self.session.lifecycle.close();
            }
        }
    }

    for close in [false, true] {
        let s = Session::new();
        let mut holder = s.half(LONG_MS);
        poll_once(holder.handle.write_bytes(vec![1; HALF as usize]))
            .unwrap()
            .unwrap();
        let budget = s.budget(LONG_MS);
        let mut writer = s.half_with(budget);
        let mut write = Box::pin(writer.handle.write_bytes(vec![2; STEP as usize]));
        assert!(poll_once(&mut write).is_none());
        let next = s.line().join(stream(0), STEP);
        let hook = Arc::new(OnGrant {
            session: s.session.clone(),
            observed: AtomicU64::new(0),
            close,
        });
        let waker = Waker::from(hook.clone());
        let mut turn = Box::pin(next.turn().notified());
        assert!(
            std::future::Future::poll(turn.as_mut(), &mut Context::from_waker(&waker)).is_pending()
        );
        drop(holder.chunk());
        assert_eq!(s.queued(), 0);
        assert_eq!(hook.observed.load(Ordering::SeqCst), 0);
        let result = poll_once(&mut write).expect("grant must settle immediately");
        drop(write);
        assert_eq!(
            hook.observed.load(Ordering::SeqCst),
            STEP,
            "grant visible before successor notification"
        );
        assert_eq!(s.session.lifecycle.is_closed(), close);
        if close {
            assert_eq!(
                result.unwrap_err().to_string(),
                "E_SESSION_CLOSED",
                "close at grant must be terminal"
            );
            assert!(writer.rx.is_empty(), "closed grant must never reach bridge");
        } else {
            result.expect("live grant must succeed");
            assert_eq!(s.queued(), STEP);
            assert_eq!(writer.chunk().as_bytes(), vec![2; STEP as usize]);
        }
        assert_eq!(s.queued(), 0, "granted bytes must be returned");
        drop(turn);
        drop(next);
        assert!(s.line().is_empty());
        assert!(s.server.stream_send_line.is_empty());
    }
}

#[tokio::test(start_paused = true)]
async fn bypassed_stream_keeps_priority_over_another_waiter() {
    let s = Session::new();
    let mut first = s.half_with(StreamBudget {
        max_stream: STEP,
        ..s.budget(LONG_MS)
    });
    let mut bypass = s.half(LONG_MS);
    let mut last = s.half(LONG_MS);
    let mut shelf = s.half(LONG_MS);
    poll_once(first.handle.write_bytes(vec![1; STEP as usize]))
        .unwrap()
        .unwrap();
    let private = first.chunk();
    poll_once(shelf.handle.write_bytes(vec![2; STEP as usize]))
        .unwrap()
        .unwrap();
    let mut shared = shelf.chunk();
    let mut a = Box::pin(first.handle.write_bytes(vec![3; STEP as usize]));
    let mut b = Box::pin(bypass.handle.write_bytes(vec![4; STEP as usize]));
    let mut c = Box::pin(last.handle.write_bytes(vec![5; STEP as usize]));
    assert!(poll_once(&mut a).is_none());
    assert!(poll_once(&mut b).is_none());
    assert!(poll_once(&mut c).is_none());
    assert_eq!(s.line().len(), 3);
    shared.release_part(STEP as usize);
    poll_once(&mut b)
        .expect("middle writer bypasses private blockage")
        .unwrap();
    drop(b);
    let admitted = bypass.chunk();
    assert_eq!(admitted.as_bytes(), vec![4; STEP as usize]);
    assert_eq!(s.line().len(), 2);
    // Restoring private room also frees one shared step. Poll the younger
    // writer first so a rotation of the skipped ticket becomes observable.
    drop(private);
    assert!(
        poll_once(&mut c).is_none(),
        "skipped head must precede younger survivor"
    );
    assert!(last.rx.is_empty());
    poll_once(&mut a)
        .expect("older survivor receives restored credit")
        .unwrap();
    drop(a);
    let older = first.chunk();
    assert_eq!(older.as_bytes(), vec![3; STEP as usize]);
    assert_eq!(s.queued(), HALF);
    drop(admitted);
    poll_once(&mut c)
        .expect("younger survivor follows older grant")
        .unwrap();
    drop(c);
    assert_eq!(last.chunk().as_bytes(), vec![5; STEP as usize]);
    drop(older);
    assert_eq!(s.queued(), 0);
    assert!(s.line().is_empty());
}

/// A grant that lands as the session ends is dropped outside the line's lock
/// (its release takes that lock) and the write fails; nothing leaks, nothing
/// deadlocks.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_grant_racing_the_sessions_end_is_given_back_outside_the_lock_l1() {
    for round in 0..2000u32 {
        let s = Session::new();
        let mut holder = s.half(LONG_MS);
        settled(holder.write(HALF)).await.expect("admitted");
        let mut parked = s.half(LONG_MS);
        let write = park(&s, &parked, HALF).await;
        let held = holder.chunk();
        let session = Arc::clone(&s.session);
        let closer = tokio::task::spawn_blocking(move || {
            for _ in 0..(round % 64) {
                std::hint::spin_loop();
            }
            session.lifecycle.close();
        });
        drop(held);
        closer.await.expect("closer");
        if let Err(e) = settled(write).await {
            assert_eq!(e, "E_SESSION_CLOSED", "round {round}");
        }
        while let Ok(cmd) = parked.rx.try_recv() {
            drop(cmd);
        }
        assert_eq!(s.line().len(), 0, "round {round}");
        assert_eq!(s.queued(), 0, "round {round}");
    }
}

/// Writers on several streams of one session, room for one piece at a time,
/// bridges giving bytes back from other threads: every admission after the
/// first rests on exactly one release, the last on one last single release.
/// A lost wake shows as a write that waits to its deadline.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn writers_racing_single_releases_never_wait_to_their_deadline() {
    const STREAMS: usize = 4;
    const ROUNDS: u32 = 4000;
    let s = Session::new();
    let budget = || StreamBudget {
        max_session: 2 * (HALF / 2),
        ..s.budget(2_000)
    };
    let mut handles = Vec::new();
    let mut drains = Vec::new();
    for _ in 0..STREAMS {
        let (tx, mut rx) = mpsc::channel::<StreamCmd>(STREAM_CHANNEL_CAPACITY);
        handles.push(Arc::new(ClientUniSendHandle::new_with_budget(
            tx,
            Some(budget()),
        )));
        drains.push(tokio::spawn(async move {
            let mut n = 0u32;
            while let Some(cmd) = rx.recv().await {
                n = n.wrapping_add(1);
                for _ in 0..(n % 64) {
                    std::hint::spin_loop();
                }
                drop(cmd);
            }
        }));
    }
    let started = tokio::time::Instant::now();
    for round in 0..ROUNDS {
        let writes: Vec<_> = handles
            .iter()
            .map(|handle| {
                let handle = Arc::clone(handle);
                tokio::spawn(async move { handle.write_bytes(vec![1; (HALF / 2) as usize]).await })
            })
            .collect();
        for write in writes {
            let outcome = tokio::time::timeout(BOUND, write)
                .await
                .expect("settles")
                .expect("task");
            assert!(outcome.is_ok(), "round {round}: {outcome:?}");
        }
        assert!(started.elapsed() < Duration::from_secs(120), "time limit");
    }
    drop(handles);
    for drain in drains {
        tokio::time::timeout(BOUND, drain)
            .await
            .expect("drained")
            .expect("drain task");
    }
    assert_eq!(s.line().len(), 0);
    assert_eq!(s.queued(), 0);
}

// Complement the multithreaded races with one synchronous poll per transition.
// A stalled task cannot hide an early grant, a changed owner or missing credit.
#[tokio::test(start_paused = true)]
async fn fitting_newcomer_and_skipped_stream_keep_their_turns() {
    let s = Session::new();
    let mut shelf = s.half(LONG_MS);
    let mut first = s.half(LONG_MS);
    let mut late = s.half(LONG_MS);
    poll_once(shelf.handle.write_bytes(vec![0; (HALF - 4096) as usize]))
        .unwrap()
        .unwrap();
    let mut held = shelf.chunk();
    let mut head = Box::pin(first.handle.write_bytes(vec![1; STEP as usize]));
    let mut small = Box::pin(late.handle.write_bytes(vec![2; 4096]));
    assert!(poll_once(&mut head).is_none());
    assert!(
        poll_once(&mut small).is_none(),
        "fitting newcomer bypassed older waiter"
    );
    assert_eq!(s.line().len(), 2);
    assert!(first.rx.is_empty() && late.rx.is_empty());
    held.release_part((STEP - 4097) as usize);
    assert!(
        poll_once(&mut head).is_none(),
        "one byte short cannot admit the head"
    );
    assert!(poll_once(&mut small).is_none());
    assert!(first.rx.is_empty() && late.rx.is_empty());
    assert_eq!(s.queued(), HALF - STEP + 1);
    held.release_part(1);
    poll_once(&mut head)
        .expect("exact restored step wakes head")
        .unwrap();
    drop(head);
    let admitted = first.chunk();
    assert_eq!(admitted.as_bytes(), vec![1; STEP as usize]);
    assert!(poll_once(&mut small).is_none());
    assert!(late.rx.is_empty());
    assert_eq!(s.queued(), HALF);
    drop(held);
    poll_once(&mut small)
        .expect("remaining credit admits newcomer")
        .unwrap();
    drop(small);
    assert_eq!(late.chunk().as_bytes(), &[2; 4096]);
    drop(admitted);
    assert_eq!(s.queued(), 0);
    assert!(s.line().is_empty());

    let mut full = s.half_with(StreamBudget {
        max_stream: STEP,
        ..s.budget(LONG_MS)
    });
    poll_once(full.handle.write_bytes(vec![3; STEP as usize]))
        .unwrap()
        .unwrap();
    let mut held = full.chunk();
    let mut blocked = Box::pin(full.handle.write_bytes(vec![4; STEP as usize]));
    assert!(poll_once(&mut blocked).is_none());
    let owner = Arc::clone(&s.line().inner().places[0].turn);
    held.release_part((STEP - 1) as usize);
    assert!(
        !s.line().inner().places[0].ready(),
        "short stream must remain ineligible"
    );
    assert!(poll_once(&mut blocked).is_none());
    poll_once(late.handle.write_bytes(vec![5; 1024]))
        .expect("skip only stream-limited waiter")
        .unwrap();
    assert_eq!(late.chunk().as_bytes(), &[5; 1024]);
    assert!(poll_once(&mut blocked).is_none());
    assert!(full.rx.is_empty());
    assert_eq!(s.queued(), 1);
    assert_eq!(s.line().len(), 1);
    assert!(
        Arc::ptr_eq(&owner, &s.line().inner().places[0].turn),
        "skipped place retains its owner"
    );
    drop(held);
    poll_once(&mut blocked)
        .expect("exact stream credit resumes skipped writer")
        .unwrap();
    drop(blocked);
    assert_eq!(full.chunk().as_bytes(), vec![4; STEP as usize]);
    assert!(s.line().is_empty());
    assert_eq!(s.queued(), 0);
}

/// R3 on the write path: a place whose own stream is short of room is
/// skipped, so a ready place behind it is admitted with no further release.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_place_short_of_room_on_its_own_stream_does_not_hold_back_the_line_r3() {
    let s = Session::new();
    let roomy = || StreamBudget {
        max_session: 1 << 30,
        ..s.budget(LONG_MS)
    };
    let mut full = s.half_with(roomy());
    settled(full.write(2 * HALF))
        .await
        .expect("fills its stream");
    let blocked = park(&s, &full, HALF).await;
    let mut held = full.chunk();
    // One byte short of a step. Releasing more would let the first
    // writer make partial progress and rejoin behind the other writer.
    held.release_part((STEP - 1) as usize);
    let other = s.half_with(roomy());
    settled(other.write(1024))
        .await
        .expect("admitted past the blocked place");
    assert!(!blocked.is_finished());
    assert!(
        full.rx.is_empty(),
        "a stream short of a step admitted no prefix"
    );
    assert_eq!(s.line().len(), 1);
    drop(held);
    settled(blocked)
        .await
        .expect("admitted once its stream drains");
}

#[tokio::test(start_paused = true)]
async fn zero_shared_byte_caps_disable_both_directions_without_joining_the_line() {
    for (global, session, refusal) in [
        (0, 4, Tier::Global),
        (4, 0, Tier::Session),
        (0, 0, Tier::Session),
    ] {
        let s = Session::new();
        let recv = StreamBudget {
            max_global: global,
            max_session: session,
            ..s.budget(100)
        };
        assert_eq!(
            recv.max_reservation(),
            0,
            "disabled shared cap {global}/{session}"
        );
        assert!(!recv.try_reserve(1), "receive charged a disabled tier");
        assert_eq!(recv.global_counter().load(Ordering::SeqCst), 0);
        assert_eq!(recv.session_counter().load(Ordering::SeqCst), 0);
        assert_eq!(recv.stream_queued.load(Ordering::SeqCst), 0);
        let send = recv.for_send();
        assert_eq!(
            send.try_reserve_send(1).err(),
            Some(refusal),
            "wrong disabled send tier"
        );
        assert_eq!(send.stream_queued.load(Ordering::SeqCst), 0);
        assert_eq!(s.queued(), 0);

        let half = s.half_with(recv);
        let ahead = s.line().join(stream(0), 1);
        let tickets = s.line().issued_tickets();
        assert!(!woken(&ahead));
        let write =
            |bytes| poll_once(half.handle.write_bytes(bytes)).expect("disabled writes never park");
        write(Vec::new()).expect("empty write");
        assert_eq!(
            write(vec![42]).unwrap_err().to_string(),
            "E_LIMIT_EXCEEDED: stream write budget cannot admit a byte"
        );
        assert!(
            !woken(&ahead),
            "a disabled write disturbed an existing waiter"
        );
        assert_eq!(s.line().len(), 1);
        assert_eq!(
            s.line().issued_tickets(),
            tickets,
            "disabled write never took a ticket"
        );
        assert!(s.server.stream_send_line.is_empty());
        assert_eq!(s.session.stream_write_wait_count.load(Ordering::SeqCst), 0);
        assert!(half.rx.is_empty());
        assert_eq!(s.queued(), 0);
        s.session.lifecycle.close();
        assert_eq!(write(vec![42]).unwrap_err().to_string(), "E_SESSION_CLOSED");
        half.handle.reset(0).expect("local reset");
        assert_eq!(write(vec![42]).unwrap_err().to_string(), "E_STREAM_RESET");
    }
}

#[tokio::test]
async fn one_byte_shared_caps_still_admit_one_byte_per_direction() {
    let s = Session::new();
    let recv = StreamBudget {
        max_global: 1,
        max_session: 1,
        ..s.budget(100)
    };
    assert!(recv.try_reserve(1), "positive receive cap lost its minimum");
    assert!(!recv.try_reserve(1));
    let mut half = s.half_with(recv.clone());
    poll_once(half.handle.write_bytes(vec![42]))
        .expect("immediate send")
        .expect("one byte fits");
    assert_eq!(s.queued(), 1);
    assert_eq!(recv.session_counter().load(Ordering::SeqCst), 1);
    drop(half.chunk());
    assert_eq!(s.queued(), 0);
    assert_eq!(recv.global_counter().load(Ordering::SeqCst), 1);
    recv.release(1);
    assert_eq!(recv.session_counter().load(Ordering::SeqCst), 0);
    assert_eq!(recv.global_counter().load(Ordering::SeqCst), 0);
}

#[tokio::test(start_paused = true)]
async fn a_client_stream_write_that_times_out_on_its_budget_is_logged_once() {
    let (tx, mut rx) = mpsc::channel(8);
    let chan = crate::client_log::ClientLogChannel::for_tests(tx, false);
    let log = chan.for_session("client-1", "127.0.0.1", 4433);
    let s = Session::new();
    for attempt in 1..=3 {
        let mut b = s.budget(100);
        b.client_log = Some(Arc::clone(&log));
        let mut half = s.half_with(b);
        settled(half.write(HALF))
            .await
            .expect("fill the session send budget");
        assert_eq!(s.queued(), HALF);
        assert!(matches!(
            rx.try_recv(),
            Err(mpsc::error::TryRecvError::Empty)
        ));
        // Observe an actual wait before its deadline. At this point the
        // two counters must differ, even on the first attempt.
        let mut pending = Box::pin(half.handle.write_bytes(vec![1]));
        assert!(poll_once(&mut pending).is_none());
        assert_eq!(
            s.session.stream_write_wait_count.load(Ordering::SeqCst),
            attempt,
            "one session wait before expiry"
        );
        assert_eq!(
            s.server.stream_write_wait_count.load(Ordering::SeqCst),
            attempt,
            "one server wait before expiry"
        );
        assert_eq!(
            s.session.stream_write_timeout_count.load(Ordering::SeqCst),
            attempt - 1,
            "session timeout cannot precede expiry"
        );
        assert_eq!(
            s.server.stream_write_timeout_count.load(Ordering::SeqCst),
            attempt - 1,
            "server timeout cannot precede expiry"
        );
        let start = tokio::time::Instant::now();
        assert_eq!(
            tokio::time::timeout(BOUND, pending)
                .await
                .expect("bounded write")
                .unwrap_err()
                .to_string(),
            "E_BACKPRESSURE_TIMEOUT"
        );
        assert_eq!(start.elapsed(), Duration::from_millis(100));
        assert_eq!(
            s.session.stream_write_wait_count.load(Ordering::SeqCst),
            attempt
        );
        assert_eq!(
            s.session.stream_write_timeout_count.load(Ordering::SeqCst),
            attempt
        );
        assert_eq!(
            s.server.stream_write_timeout_count.load(Ordering::SeqCst),
            attempt,
            "server timeout on expiry"
        );
        assert_eq!(
            s.server.stream_write_wait_count.load(Ordering::SeqCst),
            attempt,
            "no second wait on expiry"
        );
        if attempt == 1 {
            let event = rx.try_recv().expect("real write did not report timeout");
            assert_eq!(event.level, crate::LogLevel::Warn);
            assert_eq!(
                event.msg,
                "backpressure timeout: stream write (E_BACKPRESSURE_TIMEOUT)"
            );
        }
        assert!(
            matches!(rx.try_recv(), Err(mpsc::error::TryRecvError::Empty)),
            "only the first blocked write may warn"
        );
        drop(half.chunk());
        assert_eq!(s.queued(), 0);
    }
}

#[tokio::test(start_paused = true)]
async fn writers_racing_single_releases_never_wait_to_their_deadline_safety() {
    let s = Session::new();
    let mut halves: Vec<_> = (0..4)
        .map(|_| {
            s.half_with(StreamBudget {
                max_session: HALF,
                ..s.budget(2_000)
            })
        })
        .collect();
    for _ in 0..2 {
        let mut writes = Vec::new();
        for (i, h) in halves.iter().enumerate() {
            let w = h.write(STEP);
            for _ in 0..16 {
                if (i == 0 && w.is_finished()) || (i > 0 && s.line().len() == i) {
                    break;
                }
                tokio::task::yield_now().await;
            }
            assert_eq!(s.line().len(), i);
            assert_eq!(w.is_finished(), i == 0);
            writes.push(w);
        }
        for (i, (w, h)) in writes.into_iter().zip(&mut halves).enumerate() {
            w.await.unwrap().unwrap();
            assert_eq!(s.line().len(), 3 - i);
            assert_eq!(s.queued(), STEP);
            let chunk = h.chunk();
            std::thread::spawn(move || drop(chunk)).join().unwrap();
        }
        assert_eq!(s.queued(), 0);
        halves.rotate_left(1);
    }

    // Force the complementary order. The previous bridge refunds its
    // only credit before the next writer can join the line.
    for h in &mut halves {
        assert_eq!(s.queued(), 0);
        h.write(STEP).await.unwrap().unwrap();
        assert_eq!(s.line().len(), 0);
        assert_eq!(s.queued(), STEP);
        let chunk = h.chunk();
        std::thread::spawn(move || drop(chunk)).join().unwrap();
    }
    assert_eq!(s.queued(), 0);
}
