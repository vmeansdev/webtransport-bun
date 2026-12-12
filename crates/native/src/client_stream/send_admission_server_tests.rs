//! The server send line on plain counters: which session may take global
//! bytes, when a session holds an entry, and who is woken after every change.

use super::send_admission::{LinePlace, StreamRoom, Turn};
use super::send_admission_server::{GlobalTier, ServerSendLine};
use super::send_budget::Tier;
use super::*;
use crate::server_metrics::ServerMetrics;
use crate::session_registry::SessionMetrics;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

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
            .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |room| {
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
    assert!(granted(attempt(&pa, &global)).is_some());
    assert!(woken(&pb), "a leaving the server line woke b");
    assert!(granted(attempt(&pb, &global)).is_some());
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
    assert!(granted(turn).is_some());
    assert_eq!(server.len(), 0);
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
