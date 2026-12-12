//! Unit tests for the send-side reservation: tier order, rollback, and partial release.

use super::send_budget::{SendReservation, Tier};
use super::*;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

const STREAM_CAP: u64 = 1000;
const SESSION_CAP: u64 = 4000;
const GLOBAL_CAP: u64 = 16_000;

fn send_budget() -> StreamBudget {
    StreamBudget {
        server_metrics: Arc::new(crate::server_metrics::ServerMetrics::default()),
        session_metrics: Arc::new(crate::session_registry::SessionMetrics::default()),
        stream_queued: Arc::new(AtomicU64::new(0)),
        max_global: GLOBAL_CAP,
        max_session: SESSION_CAP,
        max_stream: STREAM_CAP,
        capacity_notify: StreamBudget::new_notify(),
        direction: BudgetDirection::Receive,
        backpressure_timeout_ms: 1000,
        client_log: None,
    }
    .for_send()
}

/// (stream, session, global) send counters.
fn counters(b: &StreamBudget) -> (u64, u64, u64) {
    (
        b.stream_queued.load(Ordering::SeqCst),
        b.session_metrics.queued_bytes_send.load(Ordering::SeqCst),
        b.server_metrics
            .queued_bytes_global_send
            .load(Ordering::SeqCst),
    )
}

fn reserve(b: &StreamBudget, n: u64) -> SendReservation {
    match b.try_reserve_send(n) {
        Ok(reservation) => reservation,
        Err(tier) => panic!("{n} bytes refused by {tier:?}"),
    }
}

#[test]
fn a_send_reservation_takes_all_three_send_counters_and_no_receive_counter() {
    let b = send_budget();
    let reservation = reserve(&b, 300);
    assert_eq!(reservation.left(), 300);
    assert_eq!(counters(&b), (300, 300, 300));
    assert_eq!(b.session_metrics.queued_bytes.load(Ordering::SeqCst), 0);
    assert_eq!(
        b.server_metrics.queued_bytes_global.load(Ordering::SeqCst),
        0
    );
    drop(reservation);
    assert_eq!(counters(&b), (0, 0, 0));
}

/// Every tier is full, so the refusal names the first tier checked: the
/// stream. A global refusal would mean the global counter was tried first.
#[test]
fn the_stream_tier_is_checked_before_the_session_and_global_tiers() {
    let b = send_budget();
    b.stream_queued.store(STREAM_CAP, Ordering::SeqCst);
    b.session_metrics
        .queued_bytes_send
        .store(SESSION_CAP / 2, Ordering::SeqCst);
    b.server_metrics
        .queued_bytes_global_send
        .store(GLOBAL_CAP / 2, Ordering::SeqCst);
    assert!(matches!(b.try_reserve_send(1), Err(Tier::Stream)));
    assert_eq!(counters(&b), (STREAM_CAP, SESSION_CAP / 2, GLOBAL_CAP / 2));
}

#[test]
fn a_session_refusal_rolls_the_stream_back_and_leaves_global_alone() {
    let b = send_budget();
    b.session_metrics
        .queued_bytes_send
        .store(SESSION_CAP / 2, Ordering::SeqCst);
    b.server_metrics
        .queued_bytes_global_send
        .store(GLOBAL_CAP / 2, Ordering::SeqCst);
    assert!(matches!(b.try_reserve_send(10), Err(Tier::Session)));
    assert_eq!(counters(&b), (0, SESSION_CAP / 2, GLOBAL_CAP / 2));
}

#[test]
fn a_global_refusal_rolls_back_the_stream_and_session_exactly() {
    let b = send_budget();
    let held = reserve(&b, 100);
    b.server_metrics
        .queued_bytes_global_send
        .store(GLOBAL_CAP / 2, Ordering::SeqCst);
    assert!(matches!(b.try_reserve_send(10), Err(Tier::Global)));
    assert_eq!(counters(&b), (100, 100, GLOBAL_CAP / 2));
    b.server_metrics
        .queued_bytes_global_send
        .store(100, Ordering::SeqCst);
    drop(held);
    assert_eq!(counters(&b), (0, 0, 0));
}

#[test]
fn released_parts_sum_to_the_reservation_and_drop_frees_nothing_more() {
    let b = send_budget();
    let mut reservation = reserve(&b, 1000);
    assert_eq!(reservation.release_part(300), 300);
    assert_eq!(counters(&b), (700, 700, 700));
    assert_eq!(reservation.release_part(200), 200);
    assert_eq!(reservation.release_part(500), 500);
    assert_eq!(reservation.left(), 0);
    assert_eq!(counters(&b), (0, 0, 0));
    assert_eq!(reservation.release_part(1), 0, "nothing left to release");
    drop(reservation);
    assert_eq!(counters(&b), (0, 0, 0), "no double release on drop");
}

#[test]
fn a_part_larger_than_what_is_left_releases_only_the_rest() {
    let b = send_budget();
    let mut reservation = reserve(&b, 100);
    assert_eq!(reservation.release_part(60), 60);
    assert_eq!(reservation.release_part(500), 40);
    assert_eq!(counters(&b), (0, 0, 0));
}

#[test]
fn drop_frees_what_the_parts_did_not() {
    let b = send_budget();
    let mut reservation = reserve(&b, 900);
    reservation.release_part(400);
    assert_eq!(counters(&b), (500, 500, 500));
    drop(reservation);
    assert_eq!(counters(&b), (0, 0, 0));
}

#[test]
fn a_zero_part_releases_nothing() {
    let b = send_budget();
    let mut reservation = reserve(&b, 50);
    assert_eq!(reservation.release_part(0), 0);
    assert_eq!(counters(&b), (50, 50, 50));
}

/// A released part offers its bytes to the session line's first ready place,
/// which is how a write waiting on its own stream learns of the room.
#[test]
fn a_released_part_wakes_the_first_ready_place_in_the_session_line() {
    let b = send_budget();
    let mut reservation = reserve(&b, STREAM_CAP);
    let line = &b.session_metrics.stream_send_line;
    let place = line.join(b.stream_room(), 16);
    assert!(
        poll_once(place.turn().notified()).is_none(),
        "not ready yet"
    );
    reservation.release_part(16);
    assert!(poll_once(place.turn().notified()).is_some());
}

#[test]
fn a_send_release_through_the_budget_wakes_the_line_not_the_stream_notifier() {
    let b = send_budget();
    assert!(b.try_reserve(STREAM_CAP));
    let place = b.session_metrics.stream_send_line.join(b.stream_room(), 16);
    let notified = b.capacity_notify.notified();
    tokio::pin!(notified);
    notified.as_mut().enable();
    b.release(16);
    assert!(poll_once(place.turn().notified()).is_some());
    assert!(poll_once(notified).is_none());
}
