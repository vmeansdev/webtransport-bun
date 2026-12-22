//! The server send line on plain counters: which session may take global
//! bytes, when a session holds an entry, and who is woken after every change.

use super::send_admission::{LinePlace, StreamRoom, Turn};
use super::send_admission_server::{GlobalTier, ServerSendLine};
use super::send_budget::Tier;
use super::*;
use crate::server_metrics::ServerMetrics;
use crate::session_registry::SessionMetrics;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

const STEP: u64 = 16 * 1024;
const CAP: u64 = 256 * 1024;
/// A session's send half.
const HALF: u64 = 1024 * 1024;

fn stream(queued: u64) -> StreamRoom {
    StreamRoom {
        queued: Arc::new(AtomicU64::new(queued)),
        cap: CAP,
        max_reservation: CAP,
    }
}

fn session() -> Arc<SessionMetrics> {
    Arc::default()
}

fn join<'a>(s: &'a Arc<SessionMetrics>, server: &'a ServerSendLine) -> LinePlace<'a> {
    join_stream(s, server, stream(0))
}

fn join_stream<'a>(
    s: &'a Arc<SessionMetrics>,
    server: &'a ServerSendLine,
    room: StreamRoom,
) -> LinePlace<'a> {
    let tier = GlobalTier { session: s, server };
    s.stream_send_line.join_tiered(room, CAP, HALF, tier)
}

fn woken(place: &LinePlace<'_>) -> bool {
    poll_once(place.turn().notified()).is_some()
}

fn drain(place: &LinePlace<'_>) {
    while woken(place) {}
}

/// Global send bytes free, which an attempt takes its ask from.
struct Global(AtomicU64);

impl Global {
    fn new(room: u64) -> Self {
        Self(AtomicU64::new(room))
    }

    fn take(&self, ask: u64) -> Result<u64, Tier> {
        self.0
            .try_update(Ordering::SeqCst, Ordering::SeqCst, |room| {
                room.checked_sub(ask)
            })
            .map(|_| ask)
            .map_err(|_| Tier::Global)
    }

    fn free(&self, n: u64) {
        self.0.fetch_add(n, Ordering::SeqCst);
    }

    fn room(&self) -> u64 {
        self.0.load(Ordering::SeqCst)
    }
}

/// What `place`'s attempt came to; the ask when granted.
fn attempt(place: &LinePlace<'_>, global: &Global) -> Turn<u64> {
    place.try_turn(|| global.room(), |ask| global.take(ask))
}

fn granted(turn: Turn<u64>) -> Option<u64> {
    match turn {
        Turn::Granted(ask) => Some(ask),
        _ => None,
    }
}

fn refused(turn: Turn<u64>) -> Option<Tier> {
    match turn {
        Turn::Refused(tier) => Some(tier),
        _ => None,
    }
}

fn has_entry(s: &SessionMetrics) -> bool {
    s.stream_send_line.inner().server_entry.is_some()
}

#[test]
fn a_session_is_eligible_only_with_a_ready_place_and_room_for_its_step_s1() {
    let metrics = ServerMetrics::default();
    let server = &metrics.stream_send_line;
    let global = Global::new(0);
    let a = session();
    a.queued_bytes_send.store(HALF - STEP + 1, Ordering::SeqCst);
    let place = join(&a, server);
    assert_eq!(refused(attempt(&place, &global)), Some(Tier::Session));
    assert!(!has_entry(&a), "a full half holds no entry");
    a.queued_bytes_send.store(HALF - STEP, Ordering::SeqCst);
    assert_eq!(refused(attempt(&place, &global)), Some(Tier::Global));
    assert!(has_entry(&a), "room for a step: it waits for global bytes");
    drop(place);
    let b = session();
    let full = join_stream(&b, server, stream(CAP));
    assert!(matches!(attempt(&full, &global), Turn::NotYours));
    assert!(!has_entry(&b), "no ready place holds no entry");
    assert_eq!(server.len(), 0);
}

#[test]
fn an_entry_is_held_only_while_the_session_is_eligible_s2() {
    let metrics = ServerMetrics::default();
    let server = &metrics.stream_send_line;
    let global = Global::new(0);
    let a = session();
    let place = join(&a, server);
    assert_eq!(refused(attempt(&place, &global)), Some(Tier::Global));
    assert_eq!(server.len(), 1);
    a.queued_bytes_send.store(HALF, Ordering::SeqCst);
    server.wake_front();
    assert_eq!(server.len(), 0, "wake-front removed the ineligible front");
    assert!(!has_entry(&a));
    assert!(!woken(&place));
    a.queued_bytes_send.store(0, Ordering::SeqCst);
    assert_eq!(refused(attempt(&place, &global)), Some(Tier::Global));
    assert_eq!(server.len(), 1);
    drop(place);
    assert_eq!(server.len(), 0, "the last place leaving takes the entry");
}

#[test]
fn only_the_front_session_may_take_global_bytes_s3() {
    let metrics = ServerMetrics::default();
    let server = &metrics.stream_send_line;
    let global = Global::new(0);
    let (a, b) = (session(), session());
    let pa = join(&a, server);
    let pb = join(&b, server);
    assert_eq!(refused(attempt(&pa, &global)), Some(Tier::Global));
    global.free(CAP);
    drain(&pa);
    let mut asked = false;
    let turn = pb.try_turn(
        || global.room(),
        |ask| {
            asked = true;
            global.take(ask)
        },
    );
    assert!(matches!(turn, Turn::NotYours));
    assert!(!asked, "b never attempted behind a");
    assert!(woken(&pa), "b's join woke the front");
    assert_eq!(server.len(), 2);
    drain(&pb);
    assert_eq!(
        granted(attempt(&pa, &global)),
        Some(STEP),
        "contended front takes exactly one step"
    );
    assert!(woken(&pb), "a leaving the server line woke b");
    assert_eq!(
        granted(attempt(&pb, &global)),
        Some(CAP - STEP),
        "sole successor takes all remaining credit"
    );
    assert_eq!(global.room(), 0);
    assert_eq!(server.len(), 0);
}

#[test]
fn a_session_holds_one_entry_however_often_it_is_refused() {
    let metrics = ServerMetrics::default();
    let server = &metrics.stream_send_line;
    let global = Global::new(0);
    let (a, b) = (session(), session());
    let pa = join(&a, server);
    let pb = join(&b, server);
    let pb2 = join_stream(&b, server, stream(0));
    for _ in 0..3 {
        attempt(&pa, &global);
        attempt(&pb, &global);
        attempt(&pb2, &global);
    }
    assert_eq!(server.len(), 2);
}

#[test]
fn a_refused_front_waits_and_a_session_refusal_gives_up_the_entry_s4() {
    let metrics = ServerMetrics::default();
    let server = &metrics.stream_send_line;
    let global = Global::new(0);
    let (a, b) = (session(), session());
    let pa = join(&a, server);
    let pb = join(&b, server);
    assert_eq!(refused(attempt(&pa, &global)), Some(Tier::Global));
    assert!(matches!(attempt(&pb, &global), Turn::NotYours));
    drain(&pa);
    assert_eq!(refused(attempt(&pa, &global)), Some(Tier::Global));
    assert_eq!(server.len(), 2, "a refused front keeps its entry");
    assert!(!woken(&pb));
    let turn = pa.try_turn(|| CAP, |_| Err::<u64, _>(Tier::Session));
    assert_eq!(refused(turn), Some(Tier::Session));
    assert!(!has_entry(&a));
    assert!(woken(&pb), "the entry it gave up woke the next front");
}

#[test]
fn a_release_between_the_refused_attempt_and_the_join_is_not_lost_s4() {
    let metrics = ServerMetrics::default();
    let server = &metrics.stream_send_line;
    let global = Global::new(0);
    let a = session();
    let place = join(&a, server);
    let mut attempts = 0;
    let turn = place.try_turn(
        || global.room(),
        |ask| {
            attempts += 1;
            let refused = global.take(ask);
            if attempts == 1 {
                // A release elsewhere that read the server line empty: it
                // wakes nobody.
                global.free(CAP);
                server.wake_front();
            }
            refused
        },
    );
    assert_eq!(attempts, 2, "joined as the front, it tried once more");
    assert_eq!(
        granted(turn),
        Some(CAP),
        "retry uses all newly released credit"
    );
    assert_eq!(server.len(), 0);
}

#[test]
fn a_session_refused_on_the_second_attempt_releases_the_front() {
    let server = ServerSendLine::default();
    let a = session();
    let place = join(&a, &server);
    let mut attempts = [Tier::Global, Tier::Session].into_iter();
    let outcome = place.try_turn(|| CAP, |_| Err::<(), _>(attempts.next().unwrap()));
    assert!(matches!(outcome, Turn::Refused(Tier::Session)));
    assert!(server.is_empty());
    assert!(!has_entry(&a));
}

#[test]
fn two_sessions_that_both_saw_an_empty_line_end_up_one_behind_the_other() {
    let metrics = ServerMetrics::default();
    let server = &metrics.stream_send_line;
    let global = Global::new(0);
    let (a, b) = (session(), session());
    let pa = join(&a, server);
    let pb = join(&b, server);
    let barrier = std::sync::Barrier::new(2);
    std::thread::scope(|scope| {
        for place in [&pa, &pb] {
            let (global, barrier) = (&global, &barrier);
            scope.spawn(move || {
                let mut first = true;
                place.try_turn(
                    || global.room(),
                    |ask| {
                        if std::mem::take(&mut first) {
                            barrier.wait();
                        }
                        global.take(ask)
                    },
                )
            });
        }
    });
    assert_eq!(server.len(), 2);
    let (front, back) = match (woken(&pa), woken(&pb)) {
        (true, false) => (&pa, &pb),
        (false, true) => (&pb, &pa),
        seen => panic!("the one that joined behind wakes the front only: {seen:?}"),
    };
    global.free(STEP);
    assert!(granted(attempt(front, &global)).is_some());
    assert!(woken(back), "the front leaving woke the one behind");
    global.free(STEP);
    assert!(granted(attempt(back, &global)).is_some());
}

/// A front that can no longer take a step, with no release coming to find
/// out, is removed by the next session to join, which is then woken.
#[test]
fn a_session_joining_behind_an_ineligible_front_removes_it() {
    let metrics = ServerMetrics::default();
    let server = &metrics.stream_send_line;
    let global = Global::new(0);
    let (a, b) = (session(), session());
    let pa = join(&a, server);
    let pb = join(&b, server);
    attempt(&pa, &global);
    a.queued_bytes_send.store(HALF, Ordering::SeqCst);
    assert!(matches!(attempt(&pb, &global), Turn::NotYours));
    assert!(!has_entry(&a));
    assert!(!woken(&pa));
    assert!(woken(&pb), "b is the front now");
    global.free(STEP);
    assert!(granted(attempt(&pb, &global)).is_some());
}

#[test]
fn every_removal_wakes_the_next_eligible_front_s5() {
    type Leave = fn(&Arc<SessionMetrics>, LinePlace<'_>, &Global);
    let admitted: Leave = |_, place, global| {
        global.free(STEP);
        assert!(granted(attempt(&place, global)).is_some());
    };
    let dropped: Leave = |_, place, _| drop(place);
    let half_filled: Leave = |s, place, global| {
        s.queued_bytes_send.store(HALF, Ordering::SeqCst);
        assert_eq!(refused(attempt(&place, global)), Some(Tier::Session));
    };
    let stream_filled: Leave = |_, place, global| {
        place.try_turn(|| 0, |_| Err::<u64, _>(Tier::Stream));
        drop(place);
        let _ = global;
    };
    for (name, leave) in [
        ("admitted", admitted),
        ("dropped", dropped),
        ("its half filled", half_filled),
        ("refused by its stream", stream_filled),
    ] {
        let metrics = ServerMetrics::default();
        let server = &metrics.stream_send_line;
        let global = Global::new(0);
        let (a, b) = (session(), session());
        let pa = join(&a, server);
        let pb = join(&b, server);
        attempt(&pa, &global);
        attempt(&pb, &global);
        drain(&pb);
        leave(&a, pa, &global);
        assert!(woken(&pb), "{name}: b is offered the turn");
        assert!(!has_entry(&a), "{name}");
        assert_eq!(server.len(), 1, "{name}");
    }
}

#[test]
fn wake_front_skips_dead_and_ineligible_sessions_and_wakes_the_first_eligible() {
    let metrics = ServerMetrics::default();
    let server = &metrics.stream_send_line;
    let global = Global::new(0);
    let (a, b, c) = (session(), session(), session());
    let pa = join(&a, server);
    let pb = join(&b, server);
    let pc = join(&c, server);
    attempt(&pa, &global);
    attempt(&pb, &global);
    attempt(&pc, &global);
    let dead = session();
    {
        // Its place is never let go, so only its metrics going removes it.
        let place = join(&dead, server);
        attempt(&place, &global);
        #[expect(
            clippy::mem_forget,
            reason = "the dead session must keep its place forever so only its metrics going removes it"
        )]
        std::mem::forget(place);
    }
    [&pa, &pb, &pc].into_iter().for_each(drain);
    b.queued_bytes_send.store(HALF, Ordering::SeqCst);
    drop(pa);
    assert_eq!(server.len(), 2, "a's entry went, then b's, ineligible");
    assert!(woken(&pc), "b cannot take a step, so c is woken");
    assert!(!woken(&pb));
    assert!(!has_entry(&b));
    let gone = Arc::downgrade(&dead);
    drop(dead);
    assert!(gone.upgrade().is_none());
    drop(pc);
    assert_eq!(server.len(), 0, "the dead session's entry is removed");
}

#[test]
fn a_woken_place_of_a_session_behind_the_front_wakes_the_front_s6() {
    let metrics = ServerMetrics::default();
    let server = &metrics.stream_send_line;
    let global = Global::new(0);
    let (a, b) = (session(), session());
    let pa = join(&a, server);
    let pb = join(&b, server);
    attempt(&pa, &global);
    attempt(&pb, &global);
    drain(&pa);
    // b's own release woke b; the bytes are not b's to take.
    global.free(STEP);
    assert!(matches!(attempt(&pb, &global), Turn::NotYours));
    assert!(woken(&pa));
    assert!(granted(attempt(&pa, &global)).is_some());
}

#[test]
fn a_session_alone_in_the_server_line_asks_for_the_room_there_is() {
    let metrics = ServerMetrics::default();
    let server = &metrics.stream_send_line;
    let global = Global::new(0);
    let (a, b, c) = (session(), session(), session());
    let pa = join(&a, server);
    let pb = join(&b, server);
    attempt(&pa, &global);
    attempt(&pb, &global);
    global.free(4 * STEP);
    assert_eq!(
        granted(attempt(&pa, &global)),
        Some(STEP),
        "contended: a step"
    );
    drop(pb);
    let pa2 = join(&a, server);
    drop(pa);
    assert_eq!(
        granted(attempt(&pa2, &global)),
        Some(3 * STEP),
        "alone: all the room"
    );
    let pc = join(&c, server);
    assert_eq!(refused(attempt(&pc, &global)), Some(Tier::Global));
    global.free(STEP);
    assert_eq!(granted(attempt(&pc, &global)), Some(STEP));
}

/// Sessions on several threads attempt, release, wake the front and leave,
/// each lock taken in the documented order; a lock cycle would hang this test
/// past its own time limit.
#[test]
fn sessions_waking_each_others_front_take_no_lock_cycle() {
    let metrics = ServerMetrics::default();
    let server = &metrics.stream_send_line;
    let global = Global::new(STEP);
    let sessions: Vec<_> = (0..4).map(|_| session()).collect();
    let started = std::time::Instant::now();
    std::thread::scope(|scope| {
        for s in sessions.iter().chain(&sessions) {
            let global = &global;
            scope.spawn(move || {
                for round in 0..20_000u32 {
                    let place = join(s, server);
                    if let Turn::Granted(n) = attempt(&place, global) {
                        drop(place);
                        global.free(n);
                        server.wake_front();
                    } else if round % 3 == 0 {
                        server.wake_front();
                    }
                    assert!(started.elapsed().as_secs() < 60, "time limit");
                }
            });
        }
    });
    assert_eq!(server.len(), 0);
    for s in &sessions {
        assert!(!has_entry(s));
    }
}

// ----- the server line wired into the write path ----------------------------

use super::send_budget::SendChunk;
use std::time::Duration;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

const BOUND: Duration = Duration::from_secs(3);
/// Well inside every parked write's deadline.
const QUICK: Duration = Duration::from_millis(500);
const LONG_MS: u64 = 10_000;
const MIB: u64 = 1024 * 1024;

type Write = JoinHandle<std::result::Result<(), String>>;

/// One server: its metrics, and the global send half its sessions share.
struct Rig {
    metrics: Arc<ServerMetrics>,
    global_half: u64,
}

/// A session of the rig, with its own send half.
struct Sess {
    metrics: Arc<ServerMetrics>,
    session: Arc<SessionMetrics>,
    global_half: u64,
    session_half: u64,
}

/// A send half whose bridge is the test: chunks wait in `rx` until the test
/// drops them, which gives their bytes back.
struct Half {
    handle: Arc<ClientUniSendHandle>,
    rx: mpsc::Receiver<StreamCmd>,
}

impl Rig {
    fn new(global_half: u64) -> Self {
        Self {
            metrics: Arc::default(),
            global_half,
        }
    }

    fn session(&self, session_half: u64) -> Sess {
        Sess {
            metrics: Arc::clone(&self.metrics),
            session: Arc::default(),
            global_half: self.global_half,
            session_half,
        }
    }

    fn line(&self) -> &ServerSendLine {
        &self.metrics.stream_send_line
    }

    /// A session whose one write fills the global half; its chunk is held.
    async fn filled(&self) -> (Sess, Half, SendChunk) {
        let holder = self.session(self.global_half.max(MIB));
        let mut half = holder.half(LONG_MS);
        settled(half.write(self.global_half))
            .await
            .expect("fills the global half");
        let chunk = half.chunk();
        (holder, half, chunk)
    }

    async fn wait_len(&self, len: usize) {
        until(|| self.line().len() == len, "server line length").await;
    }

    fn global_queued(&self) -> u64 {
        self.metrics.queued_bytes_global_send.load(Ordering::SeqCst)
    }
}

impl Sess {
    fn budget(&self, timeout_ms: u64) -> StreamBudget {
        StreamBudget {
            server_metrics: Arc::clone(&self.metrics),
            session_metrics: Arc::clone(&self.session),
            stream_queued: Arc::new(AtomicU64::new(0)),
            max_global: 2 * self.global_half,
            max_session: 2 * self.session_half,
            max_stream: self.global_half.max(MIB),
            capacity_notify: StreamBudget::new_notify(),
            direction: BudgetDirection::Receive,
            backpressure_timeout_ms: timeout_ms,
            client_log: None,
        }
    }

    fn half(&self, timeout_ms: u64) -> Half {
        let (tx, rx) = mpsc::channel(STREAM_CHANNEL_CAPACITY);
        Half {
            handle: Arc::new(ClientUniSendHandle::new_with_budget(
                tx,
                Some(self.budget(timeout_ms)),
            )),
            rx,
        }
    }

    fn entry(&self) -> bool {
        has_entry(&self.session)
    }

    fn places(&self) -> usize {
        self.session.stream_send_line.inner().places.len()
    }
}

impl Half {
    fn write(&self, len: u64) -> Write {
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

    async fn next_chunk(&mut self) -> SendChunk {
        match tokio::time::timeout(BOUND, self.rx.recv()).await {
            Ok(Some(StreamCmd::Data(chunk))) => chunk,
            other => panic!("no chunk in time: {:?}", other.map(|c| c.is_some())),
        }
    }
}

async fn until(mut done: impl FnMut() -> bool, what: &str) {
    let deadline = tokio::time::Instant::now() + BOUND;
    while !done() {
        assert!(
            tokio::time::Instant::now() < deadline,
            "never reached: {what}"
        );
        tokio::time::sleep(Duration::from_millis(1)).await;
    }
}

async fn settled(write: Write) -> std::result::Result<(), String> {
    tokio::time::timeout(BOUND, write)
        .await
        .expect("the write settles in time")
        .expect("write task")
}

/// Settles well inside its deadline.
async fn quickly(write: Write, what: &str) -> std::result::Result<(), String> {
    tokio::time::timeout(QUICK, write)
        .await
        .unwrap_or_else(|_| panic!("{what}: still waiting"))
        .expect("write task")
}

async fn pending(write: &Write) -> bool {
    tokio::time::sleep(Duration::from_millis(60)).await;
    !write.is_finished()
}

/// (a) S5: the front session's only place goes right after the release woke
/// it, before it could take the bytes. The next session takes them, with no
/// further release, long before its deadline.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_front_sessions_only_place_dropped_after_its_wake_passes_the_turn_s5() {
    let rig = Rig::new(2 * STEP);
    let (_holder, _h, mut held) = rig.filled().await;
    let a = rig.session(MIB);
    let ha = a.half(LONG_MS);
    let mut front = Box::pin(ha.handle.write_bytes(vec![7; STEP as usize]));
    assert!(poll_once(&mut front).is_none(), "a parks");
    assert!(a.entry(), "a is the front");
    let b = rig.session(MIB);
    let hb = b.half(LONG_MS);
    let wb = hb.write(STEP);
    rig.wait_len(2).await;
    held.release_part(STEP as usize);
    drop(front);
    quickly(wb, "b").await.expect("b is admitted");
    assert_eq!(rig.line().len(), 0);
    assert_eq!(a.places(), 0);
}

/// (b) S5: the same with the front session closed instead.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_front_session_closed_after_its_wake_passes_the_turn_s5() {
    let rig = Rig::new(2 * STEP);
    let (_holder, _h, mut held) = rig.filled().await;
    let a = rig.session(MIB);
    let ha = a.half(LONG_MS);
    let mut front = Box::pin(ha.handle.write_bytes(vec![7; STEP as usize]));
    assert!(poll_once(&mut front).is_none(), "a parks");
    let b = rig.session(MIB);
    let hb = b.half(LONG_MS);
    let wb = hb.write(STEP);
    rig.wait_len(2).await;
    held.release_part(STEP as usize);
    a.session.lifecycle.close();
    let closed = poll_once(&mut front).expect("a settles at once");
    assert_eq!(
        closed.map_err(|e| e.to_string()),
        Err("E_SESSION_CLOSED".into())
    );
    quickly(wb, "b").await.expect("b is admitted");
    assert_eq!(rig.line().len(), 0);
}

/// (c) The front session takes a step that fills its own half, its bridge
/// sends nothing, and its next piece waits on its own stream-ready place: it
/// holds no entry, so the next release admits the other session at once.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_front_session_whose_half_fills_with_a_stalled_bridge_delays_nobody() {
    let rig = Rig::new(3 * STEP);
    let (_holder, _h, mut held) = rig.filled().await;
    let f = rig.session(STEP);
    let mut hf = f.half(LONG_MS);
    let writer = Arc::clone(&hf.handle);
    let mut wf = Box::pin(writer.write_bytes(vec![7; (2 * STEP) as usize]));
    assert!(poll_once(&mut wf).is_none());
    assert!(f.entry(), "an exact local step can wait for global credit");
    let b = rig.session(MIB);
    let hb = b.half(LONG_MS);
    let wb = hb.write(STEP);
    rig.wait_len(2).await;
    held.release_part(STEP as usize);
    assert!(poll_once(&mut wf).is_none());
    let stalled = hf.chunk();
    assert_eq!(stalled.as_bytes().len() as u64, STEP, "f's step");
    assert_eq!(f.places(), 1);
    assert!(!f.entry());
    assert!(b.entry());
    assert_eq!(rig.line().len(), 1, "b alone holds an entry");
    held.release_part(STEP as usize);
    quickly(wb, "b").await.expect("b is admitted");
    // Give the server one whole step of spare credit. Only F's session
    // half is full. Poll F directly so scheduler delay cannot hide a grant.
    drop(held);
    assert_eq!(rig.global_queued(), 2 * STEP);
    assert_eq!(rig.global_half - rig.global_queued(), STEP);
    f.session.stream_send_line.wake();
    assert!(
        poll_once(&mut wf).is_none(),
        "full session cannot take spare global credit"
    );
    assert!(hf.rx.is_empty());
    assert_eq!(f.session.queued_bytes_send.load(Ordering::SeqCst), STEP);
    drop(stalled);
    assert!(
        poll_once(&mut wf)
            .expect("F wakes on local release")
            .is_ok()
    );
    assert_eq!(hf.chunk().as_bytes().len() as u64, STEP);
    assert_eq!(f.places(), 0);
    assert_eq!(f.session.queued_bytes_send.load(Ordering::SeqCst), 0);
}

/// (d) A release lands between a refused attempt and the entry it creates:
/// the release saw an empty server line and woke nobody, so the attempt
/// after the join must find the bytes.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_release_between_a_refused_attempt_and_the_join_is_not_lost() {
    let rig = Rig::new(2 * STEP);
    let (_holder, _h, mut held) = rig.filled().await;
    let a = rig.session(MIB);
    let budget = a.budget(LONG_MS).for_send();
    let tier = GlobalTier {
        session: &a.session,
        server: rig.line(),
    };
    let place = a.session.stream_send_line.join_tiered(
        budget.stream_room(),
        STEP,
        StreamBudget::half(budget.max_session),
        tier,
    );
    let mut attempts = 0;
    let turn = place.try_turn(
        || budget.shared_send_room(),
        |ask| {
            attempts += 1;
            let reserved = budget.try_reserve_send(ask);
            if attempts == 1 {
                assert!(reserved.is_err());
                held.release_part(STEP as usize);
            }
            reserved
        },
    );
    assert_eq!(attempts, 2);
    assert!(matches!(turn, Turn::Granted(_)));
    assert_eq!(rig.line().len(), 0);
}

/// (e) A lone front asks for all the room there is; once a third session
/// waits behind it, a step; the third is admitted by the next release.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_lone_fronts_ask_grows_and_shrinks_as_sessions_leave_and_join() {
    let rig = Rig::new(4 * STEP);
    let (_holder, _h, mut held) = rig.filled().await;
    let a = rig.session(MIB);
    let mut ha = a.half(LONG_MS);
    let wa = ha.write(4 * STEP);
    rig.wait_len(1).await;
    let b = rig.session(MIB);
    let hb = b.half(LONG_MS);
    let wb = hb.write(STEP);
    rig.wait_len(2).await;
    wb.abort();
    rig.wait_len(1).await;
    held.release_part((2 * STEP) as usize);
    let alone = ha.next_chunk().await;
    assert_eq!(
        alone.as_bytes().len() as u64,
        2 * STEP,
        "alone: all the room"
    );
    until(|| a.entry(), "a's next piece back in the server line").await;
    let c = rig.session(MIB);
    let hc = c.half(LONG_MS);
    let wc = hc.write(STEP);
    rig.wait_len(2).await;
    held.release_part((2 * STEP) as usize);
    let shared = ha.next_chunk().await;
    assert_eq!(
        shared.as_bytes().len() as u64,
        STEP,
        "with c waiting: a step"
    );
    quickly(wc, "c").await.expect("c is admitted");
    drop((alone, shared, held));
    settled(wa).await.expect("a finishes");
}

/// A session with nothing parked does not overtake another session's parked
/// write: freed bytes are offered to the parked one, and a fresh write
/// arriving before it takes them joins the server line behind it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_sessions_fresh_write_does_not_overtake_another_sessions_parked_write() {
    let rig = Rig::new(2 * STEP);
    let (_holder, _h, mut held) = rig.filled().await;
    let b = rig.session(MIB);
    let hb = b.half(LONG_MS);
    let mut parked = Box::pin(hb.handle.write_bytes(vec![7; STEP as usize]));
    assert!(poll_once(&mut parked).is_none(), "b parks");
    held.release_part(STEP as usize);
    let a = rig.session(MIB);
    let ha = a.half(LONG_MS);
    let fresh = ha.write(STEP);
    rig.wait_len(2).await;
    assert!(pending(&fresh).await, "the room is b's");
    assert!(poll_once(&mut parked).expect("b takes it").is_ok());
    held.release_part(STEP as usize);
    quickly(fresh, "a").await.expect("then the fresh write");
}

/// Two sessions with long writes, freed a step at a time: their steps alternate.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sessions_waiting_on_the_global_half_take_turns() {
    let rig = Rig::new(4 * STEP);
    let (_holder, _h, mut held) = rig.filled().await;
    let a = rig.session(MIB);
    let mut ha = a.half(LONG_MS);
    let wa = ha.write(2 * STEP);
    rig.wait_len(1).await;
    let b = rig.session(MIB);
    let mut hb = b.half(LONG_MS);
    let wb = hb.write(2 * STEP);
    rig.wait_len(2).await;
    let mut order = Vec::new();
    let mut chunks = Vec::new();
    for _ in 0..4 {
        held.release_part(STEP as usize);
        let next = tokio::time::timeout(BOUND, async {
            tokio::select! {
                Some(StreamCmd::Data(chunk)) = ha.rx.recv() => ('a', chunk),
                Some(StreamCmd::Data(chunk)) = hb.rx.recv() => ('b', chunk),
            }
        })
        .await
        .expect("a step admitted");
        assert_eq!(next.1.as_bytes().len() as u64, STEP);
        order.push(next.0);
        chunks.push(next.1);
    }
    assert_eq!(order, ['a', 'b', 'a', 'b']);
    settled(wa).await.expect("a");
    settled(wb).await.expect("b");
}

/// Writes parked in both lines when every session ends: each settles with
/// E_SESSION_CLOSED, both lines empty, and the counters reach 0 once the
/// bridges have let their chunks go.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn server_close_settles_writes_parked_in_both_lines_and_empties_them() {
    let rig = Rig::new(4 * STEP);
    let (holder, mut hh, held) = rig.filled().await;
    let sessions: Vec<Sess> = (0..3).map(|_| rig.session(STEP)).collect();
    let mut halves = Vec::new();
    let mut writes = Vec::new();
    for s in &sessions {
        for _ in 0..2 {
            let half = s.half(LONG_MS);
            writes.push(half.write(STEP));
            halves.push(half);
        }
    }
    until(
        || sessions.iter().all(|s| s.places() == 2) && rig.line().len() == 3,
        "two places per session, every session in the server line",
    )
    .await;
    for s in sessions.iter().chain([&holder]) {
        s.session.lifecycle.close();
    }
    for write in writes {
        assert_eq!(settled(write).await, Err("E_SESSION_CLOSED".to_string()));
    }
    assert_eq!(rig.line().len(), 0);
    assert!(sessions.iter().all(|s| s.places() == 0 && !s.entry()));
    drop(held);
    while let Ok(cmd) = hh.rx.try_recv() {
        drop(cmd);
    }
    for half in &mut halves {
        while let Ok(cmd) = half.rx.try_recv() {
            drop(cmd);
        }
    }
    assert_eq!(rig.global_queued(), 0);
}

/// 500 sessions parked on the global half, one step each, served by single
/// releases of one step: every one is admitted inside the time bound.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn five_hundred_sessions_parked_on_the_global_half_are_all_admitted() {
    const SESSIONS: usize = 500;
    let rig = Rig::new(SESSIONS as u64 * STEP);
    let (_holder, _h, mut held) = rig.filled().await;
    let sessions: Vec<Sess> = (0..SESSIONS).map(|_| rig.session(MIB)).collect();
    let halves: Vec<Half> = sessions.iter().map(|s| s.half(LONG_MS)).collect();
    let writes: Vec<Write> = halves.iter().map(|h| h.write(STEP)).collect();
    rig.wait_len(SESSIONS).await;
    let started = tokio::time::Instant::now();
    for _ in 0..SESSIONS {
        held.release_part(STEP as usize);
    }
    for write in writes {
        settled(write).await.expect("admitted");
    }
    assert!(started.elapsed() < Duration::from_secs(5), "time bound");
    assert_eq!(rig.line().len(), 0);
}

/// Sessions on several threads write pieces into a global half that holds one
/// at a time, bridges giving bytes back from other threads: every admission
/// after the first rests on exactly one release in another session, the last
/// on one last single release. A lost wake shows as a write waiting to its
/// deadline.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sessions_racing_single_releases_never_wait_to_their_deadline() {
    const SESSIONS: usize = 4;
    const ROUNDS: u32 = 3000;
    let rig = Rig::new(STEP);
    let mut handles = Vec::new();
    let mut drains = Vec::new();
    let sessions: Vec<Sess> = (0..SESSIONS).map(|_| rig.session(MIB)).collect();
    for s in &sessions {
        let (tx, mut rx) = mpsc::channel::<StreamCmd>(STREAM_CHANNEL_CAPACITY);
        handles.push(Arc::new(ClientUniSendHandle::new_with_budget(
            tx,
            Some(s.budget(2_000)),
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
                tokio::spawn(async move { handle.write_bytes(vec![1; STEP as usize]).await })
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
    assert_eq!(rig.line().len(), 0);
    assert_eq!(rig.global_queued(), 0);
}

// ----- the same orders, raced on threads for thousands of rounds -----------

const RACE_ROUNDS: u32 = 2000;

/// Moves one side of a race by a round-dependent few hundred spins.
fn jitter(round: u32) {
    for _ in 0..(round % 97) * 4 {
        std::hint::spin_loop();
    }
}

async fn spin_until(mut done: impl FnMut() -> bool, what: &str) {
    let deadline = tokio::time::Instant::now() + BOUND;
    while !done() {
        assert!(
            tokio::time::Instant::now() < deadline,
            "never reached: {what}"
        );
        tokio::task::yield_now().await;
    }
}

fn off_thread(round: u32, f: impl FnOnce() + Send + 'static) -> JoinHandle<()> {
    tokio::task::spawn_blocking(move || {
        jitter(round);
        f();
    })
}

/// Drops every chunk `half` is sent until it is let go: a bridge that keeps up.
fn keep_up(mut half: Half) -> JoinHandle<()> {
    tokio::spawn(async move { while half.rx.recv().await.is_some() {} })
}

async fn race(name: &str, mut round: impl AsyncFnMut(u32)) {
    let started = tokio::time::Instant::now();
    for r in 0..RACE_ROUNDS {
        round(r).await;
        assert!(
            started.elapsed() < Duration::from_secs(60),
            "{name}: time limit"
        );
    }
}

/// (a) raced: the front's write dropped against the release that wakes it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn raced_the_front_dropped_against_its_wake() {
    race("dropped", async |r| {
        let rig = Rig::new(2 * STEP);
        let (_holder, _h, mut held) = rig.filled().await;
        let (a, b) = (rig.session(MIB), rig.session(MIB));
        let (ha, hb) = (a.half(LONG_MS), b.half(LONG_MS));
        let wa = ha.write(STEP);
        spin_until(|| rig.line().len() == 1, "a parked").await;
        let wb = hb.write(STEP);
        spin_until(|| rig.line().len() == 2, "b parked").await;
        let release = off_thread(r, move || {
            held.release_part((2 * STEP) as usize);
        });
        jitter(r.wrapping_mul(7));
        wa.abort();
        release.await.expect("release");
        settled(wb).await.expect("b is admitted");
        spin_until(|| rig.line().is_empty(), "server line empty").await;
    })
    .await;
}

/// (b) raced: the front's session closed against the release that wakes it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn raced_the_front_closed_against_its_wake() {
    race("closed", async |r| {
        let rig = Rig::new(2 * STEP);
        let (_holder, _h, mut held) = rig.filled().await;
        let (a, b) = (rig.session(MIB), rig.session(MIB));
        let (ha, hb) = (a.half(LONG_MS), b.half(LONG_MS));
        let wa = ha.write(STEP);
        spin_until(|| rig.line().len() == 1, "a parked").await;
        let wb = hb.write(STEP);
        spin_until(|| rig.line().len() == 2, "b parked").await;
        let session = Arc::clone(&a.session);
        let close = off_thread(r.wrapping_mul(7), move || session.lifecycle.close());
        let release = off_thread(r, move || {
            held.release_part((2 * STEP) as usize);
        });
        close.await.expect("close");
        release.await.expect("release");
        if let Err(e) = settled(wa).await {
            assert_eq!(e, "E_SESSION_CLOSED");
        }
        settled(wb).await.expect("b is admitted");
        spin_until(|| rig.line().is_empty(), "server line empty").await;
    })
    .await;
}

/// (c) raced: the release meant for the other session against the front
/// session's next piece finding its half full.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn raced_a_front_filling_its_half_against_the_next_release() {
    race("capped", async |r| {
        let rig = Rig::new(3 * STEP);
        let (_holder, _h, mut held) = rig.filled().await;
        let (f, b) = (rig.session(STEP), rig.session(MIB));
        let (mut hf, hb) = (f.half(LONG_MS), b.half(LONG_MS));
        let wf = hf.write(2 * STEP);
        spin_until(|| rig.line().len() == 1, "f parked").await;
        let wb = hb.write(STEP);
        spin_until(|| rig.line().len() == 2, "b parked").await;
        held.release_part(STEP as usize);
        let release = off_thread(r, move || {
            held.release_part(STEP as usize);
        });
        settled(wb).await.expect("b is admitted");
        release.await.expect("release");
        drop(hf.next_chunk().await);
        settled(wf)
            .await
            .expect("f finishes once its bridge drains");
    })
    .await;
}

/// (d) raced: a release against a write refused by the global half and
/// joining the server line; that release is the only wake there is.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn raced_a_release_against_a_refused_write_joining_the_server_line() {
    race("join", async |r| {
        let rig = Rig::new(STEP);
        let (_holder, _h, mut held) = rig.filled().await;
        let a = rig.session(MIB);
        let ha = a.half(LONG_MS);
        let release = off_thread(r, move || {
            held.release_part(STEP as usize);
        });
        let wa = ha.write(STEP);
        release.await.expect("release");
        settled(wa).await.expect("a is admitted");
        assert_eq!(rig.line().len(), 0);
    })
    .await;
}

/// (e) raced: a session leaving the server line against the release that
/// grows the lone front's ask, then a third session joining.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn raced_a_session_leaving_against_the_fronts_growing_ask() {
    race("ask", async |r| {
        let rig = Rig::new(4 * STEP);
        let (_holder, _h, mut held) = rig.filled().await;
        let (a, b, c) = (rig.session(MIB), rig.session(MIB), rig.session(MIB));
        let (ha, hb, hc) = (a.half(LONG_MS), b.half(LONG_MS), c.half(LONG_MS));
        let wa = ha.write(4 * STEP);
        spin_until(|| rig.line().len() == 1, "a parked").await;
        let wb = hb.write(STEP);
        spin_until(|| rig.line().len() == 2, "b parked").await;
        let drains = [keep_up(ha), keep_up(hb)];
        let release = off_thread(r, move || {
            held.release_part((2 * STEP) as usize);
            drop(held);
        });
        jitter(r.wrapping_mul(7));
        wb.abort();
        let wc = hc.write(STEP);
        let drained_c = keep_up(hc);
        release.await.expect("release");
        settled(wa).await.expect("a finishes");
        settled(wc).await.expect("c is admitted");
        for d in drains.into_iter().chain([drained_c]) {
            d.abort();
        }
        spin_until(|| rig.line().is_empty(), "server line empty").await;
    })
    .await;
}

/// (f) raced: two sessions refused at once by the global half, so both saw
/// the server line empty, against two single releases.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn raced_two_sessions_that_both_saw_an_empty_server_line() {
    race("both", async |r| {
        let rig = Rig::new(2 * STEP);
        let (_holder, _h, held) = rig.filled().await;
        let (a, b) = (rig.session(MIB), rig.session(MIB));
        let (ha, hb) = (a.half(LONG_MS), b.half(LONG_MS));
        let held = Arc::new(std::sync::Mutex::new(held));
        let releases: Vec<_> = (0..2u32)
            .map(|i| {
                let held = Arc::clone(&held);
                off_thread(r.wrapping_add(i * 31), move || {
                    held.lock().unwrap().release_part(STEP as usize);
                })
            })
            .collect();
        let (wa, wb) = (ha.write(STEP), hb.write(STEP));
        for release in releases {
            release.await.expect("release");
        }
        settled(wa).await.expect("a is admitted");
        settled(wb).await.expect("b is admitted");
        assert_eq!(rig.line().len(), 0);
    })
    .await;
}

// A paused current-thread runtime keeps the deadline fixed while we arrange
// the queues. Awaiting a parked write still fails on a lost wake via timeout.
fn controlled_write(
    h: &Half,
    len: u64,
) -> impl Future<Output = std::result::Result<(), String>> + use<> {
    let handle = h.handle.clone();
    async move {
        handle
            .write_bytes(vec![7; len as usize])
            .await
            .map_err(|e| e.to_string())
    }
}

#[tokio::test(start_paused = true)]
async fn five_hundred_sessions_parked_on_the_global_half_are_all_admitted_safety() {
    let rig = Rig::new(500 * STEP);
    let (_holder, _h, mut held) = rig.filled().await;
    let halves: Vec<_> = (0..500).map(|_| rig.session(MIB).half(LONG_MS)).collect();
    let writes: Vec<_> = halves.iter().map(|h| h.write(STEP)).collect();
    for _ in 0..500 {
        if rig.line().len() == 500 {
            break;
        }
        tokio::task::yield_now().await;
    }
    assert_eq!(rig.line().len(), 500);
    for _ in 0..500 {
        held.release_part(STEP as usize);
    }
    for w in writes {
        w.await.unwrap().unwrap();
    }
    assert_eq!(rig.line().len(), 0);
    assert_eq!(rig.global_queued(), 500 * STEP);
    drop(halves);
    assert_eq!(rig.global_queued(), 0);
}

#[derive(Default)]
struct AdmissionWake(std::sync::atomic::AtomicBool);

impl std::task::Wake for AdmissionWake {
    fn wake(self: Arc<Self>) {
        self.0.store(true, Ordering::SeqCst);
    }
}

struct ParkedWrite {
    signal: Arc<AdmissionWake>,
    write: std::pin::Pin<Box<dyn Future<Output = std::result::Result<(), String>>>>,
}

impl ParkedWrite {
    fn new(h: &Half, len: u64) -> Self {
        Self {
            signal: Arc::default(),
            write: Box::pin(controlled_write(h, len)),
        }
    }

    fn park(&mut self) {
        let waker = std::task::Waker::from(self.signal.clone());
        let mut cx = std::task::Context::from_waker(&waker);
        assert!(self.write.as_mut().poll(&mut cx).is_pending());
    }

    fn check_wake(&self) {
        assert!(
            self.signal.0.load(Ordering::SeqCst),
            "parked write was never scheduled"
        );
    }

    // Consume a notification (including the one from joining behind a
    // front) before testing whether the next transition wakes us again.
    fn repark(&mut self) {
        self.check_wake();
        self.signal.0.store(false, Ordering::SeqCst);
        self.park();
    }

    async fn finish(self) -> std::result::Result<(), String> {
        self.check_wake();
        self.write.await
    }
}

async fn remove_front(close: bool) {
    for release_first in [false, true] {
        let rig = Rig::new(2 * STEP);
        let (_holder, _h, held) = rig.filled().await;
        let (a, b) = (rig.session(MIB), rig.session(MIB));
        let (ha, mut hb) = (a.half(LONG_MS), b.half(LONG_MS));
        let mut wa = ParkedWrite::new(&ha, STEP);
        let mut wb = ParkedWrite::new(&hb, STEP);
        wa.park();
        wb.park();
        wa.repark();
        assert_eq!(rig.line().len(), 2);
        let mut credit = Some(held);
        if release_first {
            drop(credit.take());
            wa.check_wake();
        }
        if close {
            a.session.lifecycle.close();
            assert_eq!(wa.finish().await.unwrap_err(), "E_SESSION_CLOSED");
        } else {
            drop(wa);
        }
        assert!(!a.entry());
        if !release_first {
            wb.repark();
        }
        drop(credit);
        wb.finish().await.unwrap();
        assert_eq!(rig.line().len(), 0);
        drop(hb.chunk());
        assert_eq!(rig.global_queued(), 0);
    }
}

#[tokio::test(start_paused = true)]
async fn raced_the_front_closed_against_its_wake_safety() {
    remove_front(true).await;
}

#[tokio::test(start_paused = true)]
async fn raced_the_front_dropped_against_its_wake_safety() {
    remove_front(false).await;
}

#[tokio::test(start_paused = true)]
async fn raced_a_front_filling_its_half_against_the_next_release_safety() {
    for early in [false, true] {
        let rig = Rig::new(3 * STEP);
        let (_holder, _h, mut held) = rig.filled().await;
        let (a, b) = (rig.session(STEP), rig.session(MIB));
        let (mut ha, mut hb) = (a.half(LONG_MS), b.half(LONG_MS));
        let mut wa = ParkedWrite::new(&ha, 2 * STEP);
        let mut wb = ParkedWrite::new(&hb, STEP);
        wa.park();
        wb.park();
        wa.repark();
        assert_eq!(rig.line().len(), 2);
        held.release_part(STEP as usize);
        if early {
            held.release_part(STEP as usize);
        }
        wa.repark();
        assert!(!a.entry());
        if !early {
            wb.repark();
            held.release_part(STEP as usize);
        }
        wb.finish().await.unwrap();
        assert_eq!(a.places(), 1);
        drop(ha.chunk());
        wa.finish().await.unwrap();
        drop((ha.chunk(), hb.chunk(), held));
        assert_eq!(rig.line().len(), 0);
        assert_eq!(rig.global_queued(), 0);
    }
}

#[tokio::test(start_paused = true)]
async fn raced_a_release_against_a_refused_write_joining_the_server_line_safety() {
    a_release_between_the_refused_attempt_and_the_join_is_not_lost_s4();
    let rig = Rig::new(STEP);
    let (_holder, _h, held) = rig.filled().await;
    let mut h = rig.session(MIB).half(LONG_MS);
    let mut w = ParkedWrite::new(&h, STEP);
    w.park();
    assert_eq!(rig.line().len(), 1);
    drop(held);
    w.finish().await.unwrap();
    drop(h.chunk());
    assert_eq!(rig.line().len(), 0);
    assert_eq!(rig.global_queued(), 0);
}

#[tokio::test(start_paused = true)]
async fn raced_a_session_leaving_against_the_fronts_growing_ask_safety() {
    for early in [false, true] {
        let rig = Rig::new(4 * STEP);
        let (_holder, _h, mut held) = rig.filled().await;
        let (mut a, b, mut c) = (
            rig.session(MIB).half(LONG_MS),
            rig.session(MIB).half(LONG_MS),
            rig.session(MIB).half(LONG_MS),
        );
        let mut wa = ParkedWrite::new(&a, 4 * STEP);
        let mut wb = ParkedWrite::new(&b, STEP);
        wa.park();
        wb.park();
        wa.repark();
        assert_eq!(rig.line().len(), 2);
        if early {
            held.release_part((2 * STEP) as usize);
        }
        drop(wb);
        if !early {
            held.release_part((2 * STEP) as usize);
        }
        wa.repark();
        let alone = a.chunk();
        assert_eq!(alone.as_bytes().len() as u64, 2 * STEP);
        let mut wc = ParkedWrite::new(&c, STEP);
        wc.park();
        wa.repark();
        assert_eq!(rig.line().len(), 2);
        drop(held);
        wa.repark();
        let shared = a.chunk();
        assert_eq!(shared.as_bytes().len() as u64, STEP);
        wc.finish().await.unwrap();
        wa.repark();
        drop((alone, shared, c.chunk()));
        wa.finish().await.unwrap();
        drop(a.chunk());
        assert_eq!(rig.line().len(), 0);
        assert_eq!(rig.global_queued(), 0);
    }
}

#[tokio::test(start_paused = true)]
async fn raced_two_sessions_that_both_saw_an_empty_server_line_safety() {
    two_sessions_that_both_saw_an_empty_line_end_up_one_behind_the_other();
    for both_released in [false, true] {
        let rig = Rig::new(2 * STEP);
        let (_holder, _h, mut held) = rig.filled().await;
        let halves = [
            rig.session(MIB).half(LONG_MS),
            rig.session(MIB).half(LONG_MS),
        ];
        let mut a = ParkedWrite::new(&halves[0], STEP);
        let mut b = ParkedWrite::new(&halves[1], STEP);
        a.park();
        b.park();
        a.repark();
        assert_eq!(rig.line().len(), 2);
        held.release_part(STEP as usize);
        if both_released {
            held.release_part(STEP as usize);
        }
        a.finish().await.unwrap();
        assert_eq!(rig.line().len(), 1);
        if !both_released {
            b.repark();
        }
        drop(held);
        b.finish().await.unwrap();
        drop(halves);
        assert_eq!(rig.global_queued(), 0);
        assert_eq!(rig.line().len(), 0);
    }
}

#[test]
fn sessions_waking_each_others_front_take_no_lock_cycle_safety() {
    let metrics = ServerMetrics::default();
    let server = &metrics.stream_send_line;
    let global = Global::new(STEP);
    let sessions: Vec<_> = (0..4).map(|_| session()).collect();
    let start = &std::sync::Barrier::new(8);
    std::thread::scope(|scope| {
        for s in sessions.iter().chain(&sessions) {
            let global = &global;
            scope.spawn(move || {
                for round in 0..4u32 {
                    let place = join(s, server);
                    start.wait();
                    if let Turn::Granted(n) = attempt(&place, global) {
                        drop(place);
                        global.free(n);
                        server.wake_front();
                    } else if round % 3 == 0 {
                        server.wake_front();
                    }
                }
            });
        }
    });
    assert_eq!(global.room(), STEP);
    assert_eq!(server.len(), 0);
    for s in &sessions {
        assert!(!has_entry(s));
    }
}

#[tokio::test(start_paused = true)]
async fn sessions_racing_single_releases_never_wait_to_their_deadline_safety() {
    let rig = Rig::new(STEP);
    let sessions: Vec<_> = (0..4).map(|_| rig.session(MIB)).collect();
    let mut halves: Vec<_> = sessions.iter().map(|s| s.half(LONG_MS)).collect();
    for _ in 0..2 {
        let mut writes = Vec::new();
        for (i, h) in halves.iter().enumerate() {
            let w = h.write(STEP);
            for _ in 0..16 {
                if (i == 0 && w.is_finished()) || (i > 0 && rig.line().len() == i) {
                    break;
                }
                tokio::task::yield_now().await;
            }
            assert_eq!(rig.line().len(), i);
            assert_eq!(w.is_finished(), i == 0);
            writes.push(w);
        }
        for (i, (w, h)) in writes.into_iter().zip(&mut halves).enumerate() {
            w.await.unwrap().unwrap();
            assert_eq!(rig.line().len(), 3 - i);
            assert_eq!(rig.global_queued(), STEP);
            let chunk = h.chunk();
            std::thread::spawn(move || drop(chunk)).join().unwrap();
        }
        assert_eq!(rig.global_queued(), 0);
        halves.rotate_left(1);
    }

    // Force the complementary order. The previous bridge refunds its
    // only credit before the next writer can join the line.
    for h in &mut halves {
        assert_eq!(rig.global_queued(), 0);
        h.write(STEP).await.unwrap().unwrap();
        assert_eq!(rig.line().len(), 0);
        assert_eq!(rig.global_queued(), STEP);
        let chunk = h.chunk();
        std::thread::spawn(move || drop(chunk)).join().unwrap();
    }
    assert_eq!(rig.global_queued(), 0);
}
