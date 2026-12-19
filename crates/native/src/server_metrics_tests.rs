use super::ServerMetrics;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;

#[test]
fn handshake_admission_allows_exact_limit_and_release_reopens_capacity() {
    let metrics = ServerMetrics::default();

    assert!(metrics.try_acquire_handshake(2));
    assert!(metrics.try_acquire_handshake(2));
    assert!(!metrics.try_acquire_handshake(2));
    assert_eq!(metrics.handshakes_in_flight.load(Ordering::Acquire), 2);

    metrics.release_handshake();
    assert_eq!(metrics.handshakes_in_flight.load(Ordering::Acquire), 1);
    assert!(metrics.try_acquire_handshake(2));
    assert!(!metrics.try_acquire_handshake(2));
    metrics.release_handshake();
    assert_eq!(metrics.handshakes_in_flight.load(Ordering::Acquire), 1);
    metrics.release_handshake();
    assert_eq!(metrics.handshakes_in_flight.load(Ordering::Acquire), 0);
}

#[test]
fn concurrent_handshake_admission_never_exceeds_cap() {
    let metrics = Arc::new(ServerMetrics::default());
    let mut threads = Vec::new();
    let start = Arc::new(std::sync::Barrier::new(32));
    for _ in 0..32 {
        let metrics = Arc::clone(&metrics);
        let start = Arc::clone(&start);
        threads.push(thread::spawn(move || {
            start.wait();
            metrics.try_acquire_handshake(4)
        }));
    }
    let admitted = threads
        .into_iter()
        .map(|thread| thread.join().expect("handshake admission worker"))
        .filter(|admitted| *admitted)
        .count();

    assert_eq!(admitted, 4);
    assert_eq!(metrics.handshakes_in_flight.load(Ordering::Acquire), 4);
}

type Admit = fn(&ServerMetrics, &AtomicU64, u64, u64) -> bool;

fn admit_via_helper(m: &ServerMetrics, session: &AtomicU64, g: u64, s: u64) -> bool {
    m.try_admit_stream_with_session(session, g, s)
}

/// Hammers `admit` from 16 threads over `sessions` sessions; returns
/// (admitted including refill, sampled global peak, sampled session peak).
/// Sampling after each attempt cannot rule out transient over-reservation.
fn hammer(admit: Admit, sessions: usize, g: u64, s: u64) -> (usize, u64, u64) {
    let metrics = Arc::new(ServerMetrics::default());
    let counters: Arc<Vec<AtomicU64>> =
        Arc::new((0..sessions).map(|_| AtomicU64::new(0)).collect());
    let peak_g = Arc::new(AtomicU64::new(0));
    let peak_s = Arc::new(AtomicU64::new(0));
    let barrier = Arc::new(std::sync::Barrier::new(16));
    let handles: Vec<_> = (0..16)
        .map(|t| {
            let barrier = Arc::clone(&barrier);
            let (metrics, counters) = (Arc::clone(&metrics), Arc::clone(&counters));
            let (peak_g, peak_s) = (Arc::clone(&peak_g), Arc::clone(&peak_s));
            thread::spawn(move || {
                let mut n = 0usize;
                barrier.wait();
                for _ in 0..1_000 {
                    let c = &counters[t % counters.len()];
                    if admit(&metrics, c, g, s) {
                        n += 1;
                    }
                    peak_g.fetch_max(
                        metrics.streams_active.load(Ordering::Relaxed),
                        Ordering::Relaxed,
                    );
                    peak_s.fetch_max(c.load(Ordering::Relaxed), Ordering::Relaxed);
                }
                n
            })
        })
        .collect();
    let admitted: usize = handles.into_iter().map(|h| h.join().unwrap()).sum();
    assert_eq!(
        metrics.streams_active.load(Ordering::Relaxed),
        admitted as u64
    );
    let sum = || {
        counters
            .iter()
            .map(|c| c.load(Ordering::Relaxed))
            .sum::<u64>()
    };
    assert_eq!(sum(), admitted as u64);
    // A worker for a full session can hold a global slot until rollback,
    // temporarily turning away the final attempt from another session.
    // Once workers stop, account for every slot and fill the available ones.
    let mut total = admitted;
    if sessions == 2 {
        assert!(admitted >= s as usize && admitted <= g as usize);
        total = refill_two_sessions(admit, &metrics, &counters, admitted, g, s);
        for counter in counters.iter() {
            let before = counter.load(Ordering::Relaxed);
            assert!(!admit(&metrics, counter, g, s));
            assert_eq!(counter.load(Ordering::Relaxed), before);
            assert_eq!(metrics.streams_active.load(Ordering::Relaxed), g);
            assert_eq!(sum(), g);
        }
    }
    (
        total,
        peak_g.load(Ordering::Relaxed),
        peak_s.load(Ordering::Relaxed),
    )
}

fn refill_two_sessions(
    admit: Admit,
    metrics: &ServerMetrics,
    counters: &[AtomicU64],
    mut total: usize,
    g: u64,
    s: u64,
) -> usize {
    for counter in counters.iter() {
        let before = counter.load(Ordering::Relaxed);
        assert!(before <= s);
        let room = (s - before).min(g - total as u64);
        for _ in 0..room {
            assert!(admit(metrics, counter, g, s));
            total += 1;
        }
        assert_eq!(counter.load(Ordering::Relaxed), before + room);
    }
    assert_eq!(total as u64, g);
    assert_eq!(metrics.streams_active.load(Ordering::Relaxed), g);
    total
}

#[test]
fn stream_admission_refills_available_slots_after_contention() {
    // The concurrent hammer can finish with every slot already occupied.
    // Force both a local and a global boundary during its refill step.
    let metrics = ServerMetrics::default();
    let counters = [AtomicU64::new(19), AtomicU64::new(8)];
    metrics.streams_active.store(27, Ordering::Relaxed);
    let total = refill_two_sessions(admit_via_helper, &metrics, &counters, 27, 30, 20);
    assert_eq!(total, 30);
    assert_eq!(counters[0].load(Ordering::Relaxed), 20);
    assert_eq!(counters[1].load(Ordering::Relaxed), 10);
}

#[test]
fn stream_admission_global_cap_binds_exactly() {
    let (admitted, pg, ps) = hammer(admit_via_helper, 16, 40, 1_000);
    assert_eq!(admitted, 40);
    assert!(pg <= 40 && ps <= 1_000);
}

#[test]
fn stream_admission_session_cap_binds_exactly() {
    // One session shared by all threads: the session cap binds first.
    let (admitted, pg, ps) = hammer(admit_via_helper, 1, 10_000, 25);
    assert_eq!(admitted, 25);
    assert!(pg <= 10_000 && ps <= 25);
}

#[test]
fn stream_admission_two_sessions_share_global_cap() {
    let (admitted, pg, ps) = hammer(admit_via_helper, 2, 30, 20);
    // 2 sessions x 20 would be 40; the global cap of 30 binds.
    assert_eq!(admitted, 30);
    assert!(pg <= 30 && ps <= 20);
}

#[test]
fn an_outstanding_global_reservation_can_temporarily_block_another_session() {
    // Model the point after reserving globally but before checking the
    // already-full session. The next test exercises the actual rollback.
    let m = ServerMetrics::default();
    let other = AtomicU64::new(9);
    m.streams_active.store(20 + 9 + 1, Ordering::Relaxed);
    assert!(!m.try_admit_stream_with_session(&other, 30, 20));
    assert_eq!(other.load(Ordering::Relaxed), 9);
    m.streams_active.fetch_sub(1, Ordering::Relaxed);
    assert!(m.try_admit_stream_with_session(&other, 30, 20));
    assert_eq!(other.load(Ordering::Relaxed), 10);
    assert_eq!(m.streams_active.load(Ordering::Relaxed), 30);
}

#[test]
fn stream_admission_rolls_back_global_when_session_cap_binds() {
    let m = ServerMetrics::default();
    let session = AtomicU64::new(2);
    m.streams_active.store(5, Ordering::Relaxed);
    assert!(!m.try_admit_stream_with_session(&session, 100, 2));
    assert_eq!(m.streams_active.load(Ordering::Relaxed), 5);
    assert_eq!(session.load(Ordering::Relaxed), 2);
    assert!(!m.try_admit_stream_with_session(&session, 5, 100));
    assert_eq!(m.streams_active.load(Ordering::Relaxed), 5);
    assert_eq!(session.load(Ordering::Relaxed), 2);
}

#[test]
fn stream_admission_release_returns_capacity() {
    use crate::client_stream::StreamGuard;
    use crate::session_registry::SessionMetrics;
    let metrics = Arc::new(ServerMetrics::default());
    let session = Arc::new(SessionMetrics::default());
    let admit = || metrics.try_admit_stream_with_session(&session.streams_uni_active, 1, 1);
    let guard = || {
        StreamGuard::server(
            Arc::clone(&metrics),
            Arc::clone(&session),
            crate::client_stream::StreamKind::Uni,
            None,
        )
    };

    assert!(admit());
    let first = guard();
    assert!(!admit());
    drop(first);
    assert_eq!(metrics.streams_active.load(Ordering::Acquire), 0);
    assert_eq!(session.streams_uni_active.load(Ordering::Acquire), 0);
    assert!(admit());
    drop(guard());
}

#[test]
fn only_the_first_abandoned_stream_is_logged_and_all_are_counted() {
    let metrics = ServerMetrics::default();
    let (tx, mut rx) = tokio::sync::mpsc::channel(4);
    metrics.set_abandoned_stream_log(&tx);

    metrics.record_stream_abandoned();

    let event = rx.try_recv().expect("the first one is logged");
    assert_eq!(event.level, crate::LogLevel::Warn);
    assert!(event.msg.contains("released by garbage collection"));
    assert!(event.msg.contains("streamsAbandoned"));
    assert_eq!(metrics.snapshot(None).streams_abandoned, Some(1.0));
    metrics.record_stream_abandoned();
    assert!(matches!(
        rx.try_recv(),
        Err(tokio::sync::mpsc::error::TryRecvError::Empty)
    ));
    assert_eq!(metrics.snapshot(None).streams_abandoned, Some(2.0));

    // The metrics outlive the server; they must not hold its log open.
    drop(tx);
    assert!(matches!(
        rx.try_recv(),
        Err(tokio::sync::mpsc::error::TryRecvError::Disconnected)
    ));
    metrics.record_stream_abandoned();
}

#[tokio::test(flavor = "current_thread")]
async fn stream_admission_guard_released_when_create_future_is_cancelled() {
    use crate::client_stream::StreamGuard;
    use crate::session_registry::SessionMetrics;

    let metrics = Arc::new(ServerMetrics::default());
    let session = Arc::new(SessionMetrics::default());
    let (started_tx, started_rx) = tokio::sync::oneshot::channel();
    let task = {
        let (metrics, session) = (Arc::clone(&metrics), Arc::clone(&session));
        tokio::spawn(async move {
            assert!(metrics.try_admit_stream_with_session(&session.streams_bidi_active, 1, 1));
            let _guard = StreamGuard::server(
                Arc::clone(&metrics),
                Arc::clone(&session),
                crate::client_stream::StreamKind::Bidi,
                None,
            );
            let _ = started_tx.send(());
            std::future::pending::<()>().await;
        })
    };
    tokio::time::timeout(std::time::Duration::from_secs(5), started_rx)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(metrics.streams_active.load(Ordering::Relaxed), 1);
    assert_eq!(session.streams_bidi_active.load(Ordering::Relaxed), 1);
    assert!(!metrics.try_admit_stream_with_session(&session.streams_bidi_active, 1, 1));
    task.abort();
    let cancelled = tokio::time::timeout(std::time::Duration::from_secs(5), task)
        .await
        .expect("aborted create task must exit")
        .expect_err("pending task cannot finish normally");
    assert!(cancelled.is_cancelled());
    assert_eq!(metrics.streams_active.load(Ordering::Relaxed), 0);
    assert_eq!(session.streams_bidi_active.load(Ordering::Relaxed), 0);
    assert!(metrics.try_admit_stream_with_session(&session.streams_bidi_active, 1, 1));
}

fn assert_drop_identity(metrics: &ServerMetrics) {
    let total = metrics.datagrams_dropped.load(Ordering::Relaxed);
    let sum = metrics
        .datagrams_dropped_rate_limited
        .load(Ordering::Relaxed)
        + metrics.datagrams_dropped_too_large.load(Ordering::Relaxed)
        + metrics
            .datagrams_dropped_queue_global
            .load(Ordering::Relaxed)
        + metrics
            .datagrams_dropped_queue_session
            .load(Ordering::Relaxed)
        + metrics
            .datagrams_dropped_transport_buffer
            .load(Ordering::Relaxed);
    assert_eq!(total, sum);
    let snap = metrics.snapshot(None);
    assert_eq!(snap.datagrams_dropped, total as f64);
    assert_eq!(
        snap.datagrams_dropped,
        snap.datagrams_dropped_rate_limited.unwrap()
            + snap.datagrams_dropped_too_large.unwrap()
            + snap.datagrams_dropped_queue_global.unwrap()
            + snap.datagrams_dropped_queue_session.unwrap()
            + snap.datagrams_dropped_transport_buffer.unwrap()
    );
}

#[test]
fn drop_snapshot_uses_only_published_reasons_during_a_recording() {
    use super::DatagramDropReason;
    let metrics = ServerMetrics::default();
    metrics.record_datagram_drop(DatagramDropReason::RateLimited);
    for _ in 0..2 {
        metrics.record_datagram_drop(DatagramDropReason::TooLarge);
    }
    for _ in 0..3 {
        metrics.record_datagram_drop(DatagramDropReason::QueueGlobal);
    }
    for _ in 0..4 {
        metrics.record_datagram_drop(DatagramDropReason::QueueSession);
    }
    metrics.fold_transport_buffer_drops(&AtomicU64::new(0), 5);
    assert_drop_identity(&metrics);

    // Pause a sixth transport eviction between its total and reason writes.
    // The exported total must describe the very same five displayed fields.
    metrics.datagrams_dropped.fetch_add(1, Ordering::Relaxed);
    let snap = metrics.snapshot(None);
    assert_eq!(snap.datagrams_dropped_rate_limited, Some(1.0));
    assert_eq!(snap.datagrams_dropped_too_large, Some(2.0));
    assert_eq!(snap.datagrams_dropped_queue_global, Some(3.0));
    assert_eq!(snap.datagrams_dropped_queue_session, Some(4.0));
    assert_eq!(snap.datagrams_dropped_transport_buffer, Some(5.0));
    assert_eq!(snap.datagrams_dropped, 15.0);
    metrics
        .datagrams_dropped_transport_buffer
        .fetch_add(1, Ordering::Relaxed);
    let after = metrics.snapshot(None);
    assert_eq!(after.datagrams_dropped_transport_buffer, Some(6.0));
    assert_eq!(after.datagrams_dropped, 16.0);
    assert_drop_identity(&metrics);
}

#[test]
fn datagram_drop_reasons_cover_all_four_ingest_paths() {
    use super::{DatagramDropReason, ReserveQueuedBytes};

    let metrics = ServerMetrics::default();
    let session = std::sync::atomic::AtomicU64::new(0);

    assert_eq!(
        metrics.try_reserve_queued_bytes_with_session(&session, 10, 100, 100),
        ReserveQueuedBytes::Ok
    );
    assert_eq!(metrics.queued_bytes_global.load(Ordering::Relaxed), 10);
    assert_eq!(session.load(Ordering::Relaxed), 10);
    ServerMetrics::release_session_queued_bytes(&session, &metrics, 10);

    metrics.record_datagram_drop(DatagramDropReason::RateLimited);
    metrics.record_datagram_drop(DatagramDropReason::TooLarge);
    assert_eq!(
        metrics.try_reserve_queued_bytes_with_session(&session, 10, 5, 100),
        ReserveQueuedBytes::Global
    );
    metrics.record_datagram_drop(DatagramDropReason::QueueGlobal);
    assert_eq!(
        metrics.try_reserve_queued_bytes_with_session(&session, 10, 100, 5),
        ReserveQueuedBytes::Session
    );
    metrics.record_datagram_drop(DatagramDropReason::QueueSession);

    assert_eq!(metrics.datagrams_dropped.load(Ordering::Relaxed), 4);
    assert_eq!(
        metrics
            .datagrams_dropped_rate_limited
            .load(Ordering::Relaxed),
        1
    );
    assert_eq!(
        metrics.datagrams_dropped_too_large.load(Ordering::Relaxed),
        1
    );
    assert_eq!(
        metrics
            .datagrams_dropped_queue_global
            .load(Ordering::Relaxed),
        1
    );
    assert_eq!(
        metrics
            .datagrams_dropped_queue_session
            .load(Ordering::Relaxed),
        1
    );
    assert_eq!(metrics.rate_limited_count.load(Ordering::Relaxed), 1);
    assert_eq!(metrics.queued_bytes_global.load(Ordering::Relaxed), 0);
    assert_eq!(session.load(Ordering::Relaxed), 0);
    assert_drop_identity(&metrics);
}

#[test]
fn session_queue_cannot_fit_matches_legal_datagram_reserve() {
    let queued = std::sync::atomic::AtomicU64::new(0);
    assert!(!ServerMetrics::session_queue_cannot_fit(&queued, 100, 10));
    queued.store(90, Ordering::Relaxed);
    assert!(!ServerMetrics::session_queue_cannot_fit(&queued, 100, 10));
    queued.store(91, Ordering::Relaxed);
    assert!(ServerMetrics::session_queue_cannot_fit(&queued, 100, 10));
    queued.store(100, Ordering::Relaxed);
    assert!(ServerMetrics::session_queue_cannot_fit(&queued, 100, 1));

    // 1150 B into 2 MiB: 1823 packets leave 702 B slack, which cannot fit 1200.
    const PACKED: u64 = 1823 * 1150;
    const SESSION_MAX: u64 = 2 * 1024 * 1024;
    const MAX_DATAGRAM: u64 = 1200;
    assert_eq!(PACKED, 2_096_450);
    assert_eq!(SESSION_MAX, 2_097_152);
    queued.store(PACKED, Ordering::Relaxed);
    assert!(ServerMetrics::session_queue_cannot_fit(
        &queued,
        SESSION_MAX,
        MAX_DATAGRAM
    ));
    assert!(!ServerMetrics::session_queue_cannot_fit(
        &queued,
        SESSION_MAX,
        702
    ));
}

/// A session budget smaller than max_datagram_size can never satisfy the
/// park condition — parking there stalls ingest forever (zero datagrams
/// ever delivered, the backpressure-suite regression). Degenerate budgets
/// must fall through to receive + actual-size reservation instead.
#[test]
fn a_budget_below_the_min_datagram_never_parks() {
    let queued = std::sync::atomic::AtomicU64::new(0);
    // Empty queue, budget 4 bytes, max datagram 1200: park would wait on a
    // release that can never come.
    assert!(!ServerMetrics::session_queue_cannot_fit(&queued, 4, 1200));
    // Even a partially filled degenerate budget must not park.
    queued.store(2, Ordering::Relaxed);
    assert!(!ServerMetrics::session_queue_cannot_fit(&queued, 4, 1200));
    // Boundary: a budget of exactly one max-size datagram parks normally.
    queued.store(1, Ordering::Relaxed);
    assert!(ServerMetrics::session_queue_cannot_fit(&queued, 1200, 1200));
    queued.store(0, Ordering::Relaxed);
    assert!(!ServerMetrics::session_queue_cannot_fit(
        &queued, 1200, 1200
    ));
}

#[test]
fn skip_queue_full_does_not_count_as_datagram_drop() {
    let metrics = ServerMetrics::default();
    metrics.record_datagram_skip_queue_full();
    assert_eq!(
        metrics.datagrams_skipped_queue_full.load(Ordering::Relaxed),
        1
    );
    assert_eq!(metrics.datagrams_dropped.load(Ordering::Relaxed), 0);
    assert_eq!(
        metrics
            .datagrams_dropped_queue_session
            .load(Ordering::Relaxed),
        0
    );
    let snap = metrics.snapshot(None);
    assert_eq!(snap.datagrams_skipped_queue_full, Some(1.0));
    assert_drop_identity(&metrics);
}

#[test]
fn snapshot_distinguishes_aggregate_limits_from_datagram_drops() {
    let metrics = ServerMetrics::default();
    metrics.rate_limited_count.fetch_add(1, Ordering::Relaxed);
    let initial = metrics.snapshot(None);
    assert_eq!(initial.rate_limited_count, 1.0);
    assert_eq!(initial.datagrams_dropped, 0.0);
    assert_eq!(initial.datagrams_dropped_rate_limited, Some(0.0));
    assert_eq!(metrics.datagrams_dropped.load(Ordering::Relaxed), 0);
    assert_eq!(
        metrics
            .datagrams_dropped_rate_limited
            .load(Ordering::Relaxed),
        0
    );
    metrics.record_datagram_drop(super::DatagramDropReason::RateLimited);
    assert_eq!(metrics.datagrams_dropped.load(Ordering::Relaxed), 1);
    assert_eq!(metrics.rate_limited_count.load(Ordering::Relaxed), 2);
    assert_drop_identity(&metrics);
}

#[test]
fn reflector_counters_export_zero_and_no_histogram_until_observed() {
    use super::ReflectSendErrorReason;

    let metrics = ServerMetrics::default();
    let snapshot = metrics.snapshot(None);
    assert_eq!(snapshot.datagram_reflect_hits, Some(0.0));
    assert_eq!(snapshot.datagram_reflect_sent, Some(0.0));
    assert_eq!(snapshot.datagram_reflect_send_errors, Some(0.0));
    assert_eq!(snapshot.datagram_reflect_queue_full, Some(0.0));
    let by_reason = snapshot
        .datagram_reflect_send_errors_by_reason
        .expect("by-reason block");
    assert_eq!(
        (
            by_reason.not_connected,
            by_reason.unsupported_by_peer,
            by_reason.too_large
        ),
        (0.0, 0.0, 0.0)
    );
    assert!(snapshot.datagram_reflect_hold.is_none());

    metrics
        .datagram_reflect_hits
        .fetch_add(3, Ordering::Relaxed);
    metrics
        .datagram_reflect_sent
        .fetch_add(2, Ordering::Relaxed);
    metrics.record_reflect_send_error(ReflectSendErrorReason::TooLarge);
    metrics
        .datagram_reflect_hold
        .observe(std::time::Duration::from_micros(40));
    let snapshot = metrics.snapshot(None);
    assert_eq!(snapshot.datagram_reflect_hits, Some(3.0));
    assert_eq!(snapshot.datagram_reflect_sent, Some(2.0));
    assert_eq!(snapshot.datagram_reflect_send_errors, Some(1.0));
    assert_eq!(
        snapshot
            .datagram_reflect_send_errors_by_reason
            .expect("by-reason")
            .too_large,
        1.0
    );
    let hold = snapshot
        .datagram_reflect_hold
        .expect("histogram after one observation");
    assert_eq!(hold.count, 1.0);
    assert!((hold.sum_secs - 0.000040).abs() < 1e-12);

    // Distinct nonzero values catch swaps and hardcoded zeroes.
    metrics.record_reflect_send_error(ReflectSendErrorReason::NotConnected);
    metrics.record_reflect_send_error(ReflectSendErrorReason::NotConnected);
    for _ in 0..3 {
        metrics.record_reflect_send_error(ReflectSendErrorReason::UnsupportedByPeer);
    }
    metrics
        .datagram_reflect_queue_full
        .fetch_add(4, Ordering::Relaxed);
    metrics
        .datagram_reflect_hits
        .fetch_add(9, Ordering::Relaxed);
    let updated = metrics.snapshot(None);
    assert_eq!(updated.datagram_reflect_hits, Some(12.0));
    assert_eq!(updated.datagram_reflect_queue_full, Some(4.0));
    assert_eq!(updated.datagram_reflect_send_errors, Some(6.0));
    let reasons = updated
        .datagram_reflect_send_errors_by_reason
        .expect("updated reasons");
    assert_eq!(
        (
            reasons.not_connected,
            reasons.unsupported_by_peer,
            reasons.too_large
        ),
        (2.0, 3.0, 1.0)
    );
}

#[test]
fn transport_buffer_drops_fold_only_what_is_new_since_the_last_read() {
    use super::DatagramDropReason;
    let metrics = ServerMetrics::default();
    let session = AtomicU64::new(0);
    metrics.record_datagram_drop(DatagramDropReason::QueueSession);
    metrics.fold_transport_buffer_drops(&session, 300);
    // A second read of the same running count adds nothing.
    metrics.fold_transport_buffer_drops(&session, 300);
    metrics.fold_transport_buffer_drops(&session, 879);
    // A stale read that lost a race to a newer one adds nothing either.
    metrics.fold_transport_buffer_drops(&session, 500);
    assert_eq!(session.load(Ordering::Relaxed), 879);
    // A stale read must not lower the watermark and re-charge the next read.
    metrics.fold_transport_buffer_drops(&session, 879);
    assert_eq!(
        metrics
            .datagrams_dropped_transport_buffer
            .load(Ordering::Relaxed),
        879
    );
    // A second session's evictions keep their own mark.
    let other = AtomicU64::new(0);
    metrics.fold_transport_buffer_drops(&other, 21);
    assert_eq!(
        metrics
            .datagrams_dropped_transport_buffer
            .load(Ordering::Relaxed),
        900
    );
    assert_eq!(metrics.datagrams_dropped.load(Ordering::Relaxed), 901);
    assert_drop_identity(&metrics);
    let snap = metrics.snapshot(None);
    assert_eq!(snap.datagrams_dropped_transport_buffer, Some(900.0));
}

#[test]
fn concurrent_transport_buffer_folds_count_each_eviction_once() {
    let metrics = Arc::new(ServerMetrics::default());
    let session = Arc::new(AtomicU64::new(0));
    let start = Arc::new(std::sync::Barrier::new(4));
    let readers: Vec<_> = (0..4)
        .map(|_| {
            let metrics = Arc::clone(&metrics);
            let session = Arc::clone(&session);
            let start = Arc::clone(&start);
            thread::spawn(move || {
                start.wait();
                for evicted in 0..=1000 {
                    metrics.fold_transport_buffer_drops(&session, evicted);
                }
            })
        })
        .collect();
    for reader in readers {
        reader.join().unwrap();
    }
    assert_eq!(
        metrics
            .datagrams_dropped_transport_buffer
            .load(Ordering::Relaxed),
        1000
    );
    assert_drop_identity(&metrics);
}

#[test]
fn stream_write_counters_reach_the_server_and_session_snapshots() {
    let metrics = ServerMetrics::default();
    metrics.stream_write_wait_count.store(5, Ordering::Relaxed);
    metrics
        .stream_write_timeout_count
        .store(2, Ordering::Relaxed);
    let snapshot = metrics.snapshot(None);
    assert_eq!(snapshot.stream_write_wait_count, 5.0);
    assert_eq!(snapshot.stream_write_timeout_count, 2.0);

    let session = crate::session_registry::SessionMetrics::default();
    session.stream_write_wait_count.store(3, Ordering::Relaxed);
    session
        .stream_write_timeout_count
        .store(1, Ordering::Relaxed);
    let snapshot = crate::session::session_metrics_snapshot_from(Some(&session));
    assert_eq!(snapshot.stream_write_wait_count, 3.0);
    assert_eq!(snapshot.stream_write_timeout_count, 1.0);
    let none = crate::session::session_metrics_snapshot_from(None);
    assert_eq!(
        (
            none.stream_write_wait_count,
            none.stream_write_timeout_count
        ),
        (0.0, 0.0)
    );
}
