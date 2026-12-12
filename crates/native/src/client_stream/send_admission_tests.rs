//! The session send line on plain counters: order, first-ready selection,
//! the step and the ask, and the tokio `Notify` behaviour the line relies on.

use super::send_admission::{ask, floor, LinePlace, StreamRoom, StreamSendLine, Turn};
use super::send_budget::Tier;
use super::*;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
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
    assert!(attempt(&a).is_some());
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
