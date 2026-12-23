use super::*;
use crate::server_metrics::ReserveQueuedBytes;
use tokio::time::{Duration, Instant, timeout};

const GLOBAL_MAX: u64 = 1 << 20;
const SESSION_MAX: u64 = 1 << 18;

fn reserve(metrics: &Arc<ServerMetrics>, sm: &Arc<SessionMetrics>, n: u64) {
    assert!(
        metrics
            .try_reserve_queued_bytes_with_session(&sm.queued_bytes, n, GLOBAL_MAX, SESSION_MAX,)
            .is_ok()
    );
}

// Dropping a queued datagram without dequeuing it (session teardown path)
// must release its global + per-session reservation. This is the P0 leak.
#[test]
fn datagram_slot_drop_releases_reservation() {
    let metrics = Arc::new(ServerMetrics::default());
    let sm = Arc::new(SessionMetrics::default());
    reserve(&metrics, &sm, 500);
    assert_eq!(metrics.queued_bytes_global.load(Ordering::Relaxed), 500);

    let slot = DatagramSlot::new(vec![0u8; 500], Arc::clone(&sm), Arc::clone(&metrics), 500);
    drop(slot);

    assert_eq!(metrics.queued_bytes_global.load(Ordering::Relaxed), 0);
    assert_eq!(sm.queued_bytes.load(Ordering::Relaxed), 0);
}

#[test]
fn datagram_reservation_teardown_before_slot_creation_balances_counters() {
    let metrics = Arc::new(ServerMetrics::default());
    let sm = Arc::new(SessionMetrics::default());
    reserve(&metrics, &sm, 500);

    let reservation = DatagramReservation::new(Arc::clone(&sm), Arc::clone(&metrics), 500);
    drop(reservation);

    assert_eq!(metrics.queued_bytes_global.load(Ordering::Relaxed), 0);
    assert_eq!(sm.queued_bytes.load(Ordering::Relaxed), 0);
}

// The normal dequeue path: take() hands the payload to JS, and the
// reservation is still released exactly once when the slot drops.
#[test]
fn datagram_slot_take_then_drop_releases_once() {
    let metrics = Arc::new(ServerMetrics::default());
    let sm = Arc::new(SessionMetrics::default());
    reserve(&metrics, &sm, 507);

    let slot = DatagramSlot::new(vec![7u8; 500], Arc::clone(&sm), Arc::clone(&metrics), 500);
    let data = slot.take();
    assert_eq!(data.len(), 500);
    assert_eq!(data.as_ref(), &[7; 500]);
    assert_eq!(metrics.queued_bytes_global.load(Ordering::Relaxed), 7);
    assert_eq!(sm.queued_bytes.load(Ordering::Relaxed), 7);
    metrics.release_datagram_capacity(&sm, 7);
}

// Many sessions abandoning queued datagrams must not accumulate the global
// budget (the attacker-accelerable exhaustion the audit flagged).
#[test]
fn churn_with_abandonment_keeps_global_bounded() {
    let metrics = Arc::new(ServerMetrics::default());
    for _ in 0..10_000 {
        let sm = Arc::new(SessionMetrics::default());
        reserve(&metrics, &sm, 1000);
        let slot = DatagramSlot::new(vec![0u8; 1000], sm, Arc::clone(&metrics), 1000);
        drop(slot); // session torn down with data still queued
    }
    assert_eq!(metrics.queued_bytes_global.load(Ordering::Relaxed), 0);
}

// A transport-owned slot pins the whole received QUIC datagram, so small
// payloads must be copied out or the retained bytes escape the reservation.
#[test]
fn small_payload_does_not_retain_transport_buffer() {
    assert!(!retains_transport_buffer(0));
    assert!(!retains_transport_buffer(1));
    assert!(!retains_transport_buffer(
        TRANSPORT_ZERO_COPY_MIN_PAYLOAD - 1
    ));
}

// The high-throughput echo path sends near-MTU datagrams and must stay
// zero-copy.
#[test]
fn large_payload_stays_zero_copy() {
    assert!(retains_transport_buffer(TRANSPORT_ZERO_COPY_MIN_PAYLOAD));
    assert!(retains_transport_buffer(
        TRANSPORT_DATAGRAM_BACKING_ESTIMATE
    ));
    assert!(retains_transport_buffer(64 * 1024));
}

// The threshold is what bounds unaccounted transport overhead to 2x the
// reserved budget; a laxer value silently reopens the accounting hole.
#[test]
fn zero_copy_threshold_bounds_backing_overhead_to_two_x() {
    const {
        assert!(TRANSPORT_ZERO_COPY_MIN_PAYLOAD * 2 >= TRANSPORT_DATAGRAM_BACKING_ESTIMATE);
    }
}

async fn with_registry_pair(check: impl AsyncFnOnce(Connection, Connection)) {
    use wtransport::{ClientConfig, Endpoint, Identity, ServerConfig};

    timeout(Duration::from_secs(10), async {
        let local = ([127, 0, 0, 1], 0);
        let server = Endpoint::server(
            ServerConfig::builder()
                .with_bind_address(local.into())
                .with_identity(Identity::self_signed(["127.0.0.1"]).unwrap())
                .build(),
        )
        .unwrap();
        let client = Endpoint::client(
            ClientConfig::builder()
                .with_bind_address(local.into())
                .with_no_cert_validation()
                .build(),
        )
        .unwrap();
        let url = format!("https://{}", server.local_addr().unwrap());
        let (sender, receiver) = tokio::join!(client.connect(url), async {
            server.accept().await.await.unwrap().accept().await.unwrap()
        });
        check(sender.unwrap(), receiver).await;
    })
    .await
    .expect("registry loopback timed out");
}

#[tokio::test]
async fn into_transport_slot_uses_the_backing_retention_policy() {
    // Keep the original backing alive to distinguish retention from copying.
    with_registry_pair(async |sender, receiver| {
        let metrics = Arc::new(ServerMetrics::default());
        let sm = Arc::new(SessionMetrics::default());
        for (len, retained) in [(1, false), (749, false), (750, true), (1100, true)] {
            let bytes = vec![0x5a; len];
            sender.send_datagram(&bytes).unwrap();
            let datagram = receiver.receive_datagram().await.unwrap();
            let original = datagram.payload();
            reserve(&metrics, &sm, len as u64);
            let slot = DatagramReservation::new(sm.clone(), metrics.clone(), len as u64)
                .into_transport_slot(datagram);
            let taken = slot.take();
            assert_eq!(taken.as_ref(), bytes.as_slice());
            assert_eq!(
                taken.as_ptr() == original.as_ptr(),
                retained,
                "length {len}"
            );
            assert_eq!(metrics.queued_bytes_global.load(Ordering::Relaxed), 0);
            assert_eq!(sm.queued_bytes.load(Ordering::Relaxed), 0);
        }
    })
    .await;
}

// Session close drops every still-queued slot; each reservation must be
// released exactly once, never twice and never leaked.
#[tokio::test(flavor = "current_thread")]
async fn queued_slots_release_once_when_channel_closes() {
    let metrics = Arc::new(ServerMetrics::default());
    let sm = Arc::new(SessionMetrics::default());
    let (tx, rx) = mpsc::channel::<DatagramSlot>(8);

    for _ in 0..4 {
        reserve(&metrics, &sm, 250);
        tx.send(DatagramSlot::new(
            vec![1u8; 250],
            Arc::clone(&sm),
            Arc::clone(&metrics),
            250,
        ))
        .await
        .expect("channel has capacity");
    }
    assert_eq!(metrics.queued_bytes_global.load(Ordering::Relaxed), 1000);

    drop(tx);
    drop(rx);

    assert_eq!(metrics.queued_bytes_global.load(Ordering::Relaxed), 0);
    assert_eq!(sm.queued_bytes.load(Ordering::Relaxed), 0);
}

fn limits() -> crate::limits::Limits {
    crate::limits::Limits {
        max_queued_bytes_global: GLOBAL_MAX,
        max_queued_bytes_per_session: SESSION_MAX,
        backpressure_timeout_ms: 500,
        ..crate::limits::Limits::default()
    }
}

async fn wait_for_datagram_backpressure_slot(
    metrics: Arc<ServerMetrics>,
    sm: Arc<SessionMetrics>,
    reserved: u64,
    deadline: Instant,
    lifecycle_closed: Arc<std::sync::atomic::AtomicBool>,
) -> std::result::Result<(), &'static str> {
    reserve_datagram_capacity(
        DatagramCapacity {
            metrics: &metrics,
            session_metrics: &sm,
            lifecycle_closed: &lifecycle_closed,
            limits: &limits(),
        },
        reserved,
        deadline,
        None,
        || true,
    )
    .await
    .map_err(|err| match err {
        DatagramCapacityError::Closed => "closed",
        DatagramCapacityError::Timeout => "timeout",
        DatagramCapacityError::QueueFull => "queue_full",
    })
}

async fn await_backpressure_waiter(
    metrics: Arc<ServerMetrics>,
    target_count: u64,
) -> std::result::Result<(), &'static str> {
    timeout(Duration::from_millis(200), async {
        while metrics.backpressure_wait_count.load(Ordering::Relaxed) < target_count {
            tokio::task::yield_now().await;
        }
    })
    .await
    .map_err(|_| "timeout")
}

#[derive(Default)]
struct ObservedWake(std::sync::atomic::AtomicBool);

impl std::task::Wake for ObservedWake {
    fn wake(self: Arc<Self>) {
        self.0.store(true, Ordering::Release);
    }
}

impl ObservedWake {
    fn seen(&self) -> bool {
        self.0.swap(false, Ordering::AcqRel)
    }
}

/// A parked send registers for every wake that can free it before it yields,
/// and for no other: its session always, the server-wide wake only while the
/// global budget holds it. A send held by its own session used to wake on
/// every stream release of the server, which slowed stream round trips
/// twelvefold at 1024 parked sends (exception 4.38).
#[tokio::test(flavor = "current_thread")]
async fn a_parked_send_hears_only_the_wakes_that_can_free_it() {
    use std::future::Future;
    use std::task::{Context, Poll, Waker};

    for (held_by, wake) in [
        ("session", "session"),
        ("session", "server"),
        ("global", "session"),
        ("global", "server"),
    ] {
        let case = format!("held by its {held_by}, {wake} wake");
        let metrics = Arc::new(ServerMetrics::default());
        let sm = Arc::new(SessionMetrics::default());
        if held_by == "session" {
            reserve(&metrics, &sm, SESSION_MAX);
        } else {
            assert!(metrics.try_reserve_queued_bytes(GLOBAL_MAX, GLOBAL_MAX));
        }
        let waiter = wait_for_datagram_backpressure_slot(
            metrics.clone(),
            sm.clone(),
            1,
            Instant::now() + Duration::from_secs(5),
            Arc::default(),
        );
        tokio::pin!(waiter);
        let observed = Arc::new(ObservedWake::default());
        let waker = Waker::from(observed.clone());
        let mut cx = Context::from_waker(&waker);
        assert!(waiter.as_mut().poll(&mut cx).is_pending(), "{case}");
        assert!(!observed.seen(), "{case}");
        if wake == "session" {
            sm.capacity_notify.notify_waiters();
        } else {
            metrics.datagram_capacity_notify.notify_waiters();
        }
        let frees = wake == "session" || held_by == "global";
        assert_eq!(observed.seen(), frees, "{case}");
        assert!(waiter.as_mut().poll(&mut cx).is_pending(), "{case}");
        assert_eq!(metrics.backpressure_wait_count.load(Ordering::Relaxed), 1);
        if held_by == "session" {
            metrics.release_datagram_capacity(&sm, SESSION_MAX);
        } else {
            metrics.release_queued_bytes(GLOBAL_MAX);
            metrics.datagram_capacity_notify.notify_waiters();
        }
        assert!(observed.seen(), "{case}: the release wakes it");
        assert_eq!(waiter.as_mut().poll(&mut cx), Poll::Ready(Ok(())), "{case}");
        metrics.release_datagram_capacity(&sm, 1);
    }
}

/// Only the front of a session's line takes budget, so a send behind it is
/// freed by the line moving, which its session announces. The server-wide wake
/// that frees the front must not reach it.
#[tokio::test(flavor = "current_thread")]
async fn a_send_behind_the_line_ignores_the_server_wide_wake() {
    use std::future::Future;
    use std::task::{Context, Poll, Waker};

    let metrics = Arc::new(ServerMetrics::default());
    let sm = Arc::new(SessionMetrics::default());
    assert!(metrics.try_reserve_queued_bytes(GLOBAL_MAX, GLOBAL_MAX));
    let send = |metrics: &Arc<ServerMetrics>| {
        wait_for_datagram_backpressure_slot(
            Arc::clone(metrics),
            sm.clone(),
            1,
            Instant::now() + Duration::from_secs(5),
            Arc::default(),
        )
    };
    let (front, behind) = (send(&metrics), send(&metrics));
    tokio::pin!(front, behind);
    let (front_woken, behind_woken) = (
        Arc::new(ObservedWake::default()),
        Arc::new(ObservedWake::default()),
    );
    let front_waker = Waker::from(front_woken.clone());
    let behind_waker = Waker::from(behind_woken.clone());
    let mut front_cx = Context::from_waker(&front_waker);
    let mut behind_cx = Context::from_waker(&behind_waker);
    assert!(front.as_mut().poll(&mut front_cx).is_pending());
    assert!(behind.as_mut().poll(&mut behind_cx).is_pending());
    metrics.datagram_capacity_notify.notify_waiters();
    assert!(front_woken.seen(), "the global budget holds the front");
    assert!(!behind_woken.seen(), "the line holds the send behind it");
    metrics.release_queued_bytes(GLOBAL_MAX);
    metrics.datagram_capacity_notify.notify_waiters();
    assert_eq!(front.as_mut().poll(&mut front_cx), Poll::Ready(Ok(())));
    assert!(behind_woken.seen(), "the front leaving moves the line");
    assert_eq!(behind.as_mut().poll(&mut behind_cx), Poll::Ready(Ok(())));
    metrics.release_datagram_capacity(&sm, 2);
}

#[tokio::test(flavor = "current_thread")]
async fn datagram_backpressure_multiple_waiters_do_not_strand() {
    let metrics = Arc::new(ServerMetrics::default());
    let sm = Arc::new(SessionMetrics::default());
    reserve(&metrics, &sm, SESSION_MAX);
    let initial_slot =
        DatagramSlot::new(vec![0u8; 100], Arc::clone(&sm), Arc::clone(&metrics), 100);

    let waiter = |metrics: Arc<ServerMetrics>, sm: Arc<SessionMetrics>| async move {
        wait_for_datagram_backpressure_slot(
            Arc::clone(&metrics),
            Arc::clone(&sm),
            100,
            Instant::now() + Duration::from_millis(500),
            Arc::new(std::sync::atomic::AtomicBool::new(false)),
        )
        .await
        .expect("waiter should acquire released capacity");
        metrics.release_datagram_capacity(&sm, 100);
    };

    let waiter_one = tokio::spawn(waiter(Arc::clone(&metrics), Arc::clone(&sm)));
    let waiter_two = tokio::spawn(waiter(Arc::clone(&metrics), Arc::clone(&sm)));

    await_backpressure_waiter(metrics.clone(), 2)
        .await
        .expect("both sends parked");
    assert_eq!(sm.datagram_bytes_waiting.load(Ordering::Relaxed), 200);
    // Only one datagram fits until that send returns its reservation.
    drop(initial_slot);

    timeout(Duration::from_secs(1), async {
        tokio::try_join!(waiter_one, waiter_two).expect("both sends complete");
    })
    .await
    .expect("all datagram waiters should be woken by successive releases");

    assert_eq!(metrics.backpressure_wait_count.load(Ordering::Relaxed), 2);
    assert_eq!(sm.datagram_bytes_waiting.load(Ordering::Relaxed), 0);
    metrics.release_datagram_capacity(&sm, SESSION_MAX - 100);
    assert_eq!(metrics.queued_bytes_global.load(Ordering::Relaxed), 0);
    assert_eq!(sm.queued_bytes.load(Ordering::Relaxed), 0);
}

#[tokio::test(flavor = "current_thread")]
async fn datagram_backpressure_parked_send_does_not_lose_single_release() {
    let metrics = Arc::new(ServerMetrics::default());
    let sm = Arc::new(SessionMetrics::default());
    reserve(&metrics, &sm, SESSION_MAX);

    let waiter = tokio::spawn(wait_for_datagram_backpressure_slot(
        Arc::clone(&metrics),
        Arc::clone(&sm),
        100,
        Instant::now() + Duration::from_millis(250),
        Arc::new(std::sync::atomic::AtomicBool::new(false)),
    ));
    await_backpressure_waiter(metrics.clone(), 1)
        .await
        .expect("waiter must park");
    metrics.release_datagram_capacity(&sm, SESSION_MAX);
    timeout(Duration::from_millis(100), waiter)
        .await
        .expect("a single release must wake the send")
        .expect("task must not panic")
        .expect("waiter should reserve capacity");

    assert_eq!(metrics.queued_bytes_global.load(Ordering::Relaxed), 100);
    assert_eq!(sm.queued_bytes.load(Ordering::Relaxed), 100);

    metrics.release_datagram_capacity(&sm, 100);

    assert_eq!(metrics.queued_bytes_global.load(Ordering::Relaxed), 0);
    assert_eq!(sm.queued_bytes.load(Ordering::Relaxed), 0);
}

#[tokio::test(flavor = "current_thread")]
async fn datagram_backpressure_global_release_wakes_other_session_waiter() {
    let metrics = Arc::new(ServerMetrics::default());
    let blocker_sm = Arc::new(SessionMetrics::default());
    reserve(&metrics, &blocker_sm, 100);
    let blocker_slot = DatagramSlot::new(
        vec![0u8; 100],
        Arc::clone(&blocker_sm),
        Arc::clone(&metrics),
        100,
    );

    let waiter_sm = Arc::new(SessionMetrics::default());

    let limits = crate::limits::Limits {
        max_queued_bytes_global: 100,
        ..limits()
    };
    let waiter = tokio::spawn({
        let metrics = metrics.clone();
        let sm = waiter_sm.clone();
        async move {
            let closed = Arc::new(std::sync::atomic::AtomicBool::new(false));
            reserve_datagram_capacity(
                DatagramCapacity {
                    metrics: &metrics,
                    session_metrics: &sm,
                    lifecycle_closed: &closed,
                    limits: &limits,
                },
                100,
                Instant::now() + Duration::from_millis(500),
                None,
                || true,
            )
            .await
        }
    });
    await_backpressure_waiter(metrics.clone(), 1)
        .await
        .expect("other session parked");
    assert_eq!(
        waiter_sm.datagram_bytes_waiting.load(Ordering::Relaxed),
        100
    );
    drop(blocker_slot);
    timeout(Duration::from_millis(250), waiter)
        .await
        .expect("global release wakes parked session")
        .expect("waiter must not panic")
        .expect("other-session waiter should reserve released global capacity");
    assert_eq!(waiter_sm.queued_bytes.load(Ordering::Relaxed), 100);

    metrics.release_datagram_capacity(&waiter_sm, 100);

    assert_eq!(metrics.queued_bytes_global.load(Ordering::Relaxed), 0);
    assert_eq!(blocker_sm.queued_bytes.load(Ordering::Relaxed), 0);
    assert_eq!(waiter_sm.queued_bytes.load(Ordering::Relaxed), 0);
}

#[tokio::test(flavor = "current_thread")]
async fn datagram_backpressure_direct_outbound_release_wakes_second_send() {
    let metrics = Arc::new(ServerMetrics::default());
    let sm = Arc::new(SessionMetrics::default());
    reserve(&metrics, &sm, SESSION_MAX);

    let second_send = tokio::spawn(wait_for_datagram_backpressure_slot(
        Arc::clone(&metrics),
        Arc::clone(&sm),
        1,
        Instant::now() + Duration::from_millis(500),
        Arc::new(std::sync::atomic::AtomicBool::new(false)),
    ));
    await_backpressure_waiter(Arc::clone(&metrics), 1)
        .await
        .expect("second send should register as parked");
    tokio::task::yield_now().await;

    metrics.release_datagram_capacity(&sm, SESSION_MAX);

    timeout(Duration::from_millis(100), second_send)
        .await
        .expect("the first outbound send's direct release must wake the second")
        .expect("second send task must not panic")
        .expect("second send should reserve the released one-datagram budget");

    metrics.release_datagram_capacity(&sm, 1);
    assert_eq!(metrics.queued_bytes_global.load(Ordering::Relaxed), 0);
    assert_eq!(sm.queued_bytes.load(Ordering::Relaxed), 0);
}

#[test]
fn datagram_backpressure_global_notifier_is_scoped_to_server_owner() {
    let owner_a = ServerMetrics::default();
    let owner_b = ServerMetrics::default();

    assert!(
        !Arc::ptr_eq(
            &owner_a.datagram_capacity_notify,
            &owner_b.datagram_capacity_notify,
        ),
        "independent server owners must not share datagram-capacity wakeups"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn datagram_backpressure_close_before_wait_registration_returns_closed() {
    let metrics = Arc::new(ServerMetrics::default());
    let sm = Arc::new(SessionMetrics::default());
    let closed = Arc::new(std::sync::atomic::AtomicBool::new(true));
    let limits = crate::limits::Limits {
        max_queued_bytes_global: 1,
        max_queued_bytes_per_session: 1,
        backpressure_timeout_ms: 500,
        ..crate::limits::Limits::default()
    };

    let result = timeout(
        Duration::from_millis(50),
        reserve_datagram_capacity(
            DatagramCapacity {
                metrics: &metrics,
                session_metrics: &sm,
                lifecycle_closed: &closed,
                limits: &limits,
            },
            1,
            Instant::now() + Duration::from_millis(500),
            None,
            || true,
        ),
    )
    .await
    .expect("a close that preceded waiter registration must be observed promptly");

    assert_eq!(result, Err(DatagramCapacityError::Closed));
    assert_eq!(metrics.queued_bytes_global.load(Ordering::Relaxed), 0);
    assert_eq!(sm.queued_bytes.load(Ordering::Relaxed), 0);
}

#[tokio::test(start_paused = true)]
async fn datagram_send_backpressure_timeout_does_not_count_as_drop() {
    let metrics = Arc::new(ServerMetrics::default());
    let sm = Arc::new(SessionMetrics::default());
    let closed = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let limits = crate::limits::Limits {
        max_queued_bytes_global: 100,
        max_queued_bytes_per_session: 100,
        backpressure_timeout_ms: 100,
        ..crate::limits::Limits::default()
    };
    assert!(
        metrics
            .try_reserve_queued_bytes_with_session(&sm.queued_bytes, 100, 100, 100)
            .is_ok()
    );

    let started = Instant::now();
    let result = timeout(
        Duration::from_millis(200),
        reserve_datagram_capacity(
            DatagramCapacity {
                metrics: &metrics,
                session_metrics: &sm,
                lifecycle_closed: &closed,
                limits: &limits,
            },
            1,
            started + Duration::from_millis(100),
            None,
            || true,
        ),
    )
    .await
    .expect("wait must expire at its own deadline");
    assert_eq!(started.elapsed(), Duration::from_millis(100));
    assert_eq!(metrics.backpressure_wait_count.load(Ordering::Acquire), 1);

    assert_eq!(result, Err(DatagramCapacityError::Timeout));
    assert_eq!(metrics.datagrams_dropped.load(Ordering::Relaxed), 0);
    assert_eq!(
        metrics
            .datagrams_dropped_queue_session
            .load(Ordering::Relaxed),
        0
    );
    assert_eq!(
        metrics
            .datagrams_dropped_queue_global
            .load(Ordering::Relaxed),
        0
    );
    assert_eq!(
        metrics.datagrams_dropped_too_large.load(Ordering::Relaxed),
        0
    );
    assert_eq!(
        metrics
            .datagrams_dropped_rate_limited
            .load(Ordering::Relaxed),
        0
    );
    assert_eq!(
        metrics.backpressure_timeout_count.load(Ordering::Relaxed),
        1
    );
}

#[tokio::test(start_paused = true)]
async fn datagram_send_global_budget_wait_does_not_count_as_drop() {
    let metrics = Arc::new(ServerMetrics::default());
    let filled = Arc::new(SessionMetrics::default());
    let waiter_sm = Arc::new(SessionMetrics::default());
    let closed = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let limits = crate::limits::Limits {
        max_queued_bytes_global: 50,
        max_queued_bytes_per_session: 100,
        backpressure_timeout_ms: 100,
        ..crate::limits::Limits::default()
    };
    assert!(
        metrics
            .try_reserve_queued_bytes_with_session(&filled.queued_bytes, 50, 50, 100)
            .is_ok()
    );

    let started = Instant::now();
    let result = timeout(
        Duration::from_millis(200),
        reserve_datagram_capacity(
            DatagramCapacity {
                metrics: &metrics,
                session_metrics: &waiter_sm,
                lifecycle_closed: &closed,
                limits: &limits,
            },
            1,
            started + Duration::from_millis(100),
            None,
            || true,
        ),
    )
    .await
    .expect("wait must expire at its own deadline");
    assert_eq!(started.elapsed(), Duration::from_millis(100));
    assert_eq!(metrics.backpressure_wait_count.load(Ordering::Acquire), 1);

    assert_eq!(result, Err(DatagramCapacityError::Timeout));
    assert_eq!(metrics.datagrams_dropped.load(Ordering::Relaxed), 0);
    assert_eq!(
        metrics
            .datagrams_dropped_queue_global
            .load(Ordering::Relaxed),
        0
    );
}

fn full_session_budget(cap: u64) -> (Arc<ServerMetrics>, Arc<SessionMetrics>) {
    let metrics = Arc::new(ServerMetrics::default());
    let sm = Arc::new(SessionMetrics::default());
    assert!(
        metrics
            .try_reserve_queued_bytes_with_session(&sm.queued_bytes, cap, GLOBAL_MAX, cap)
            .is_ok()
    );
    (metrics, sm)
}

fn parking_limits(cap: u64, timeout_ms: u64) -> crate::limits::Limits {
    crate::limits::Limits {
        max_queued_bytes_global: GLOBAL_MAX,
        max_queued_bytes_per_session: cap,
        backpressure_timeout_ms: timeout_ms,
        ..crate::limits::Limits::default()
    }
}

#[tokio::test(flavor = "current_thread")]
async fn datagram_send_larger_than_session_budget_fails_queue_full_without_waiting() {
    let (metrics, sm) = full_session_budget(100);
    let closed = Arc::new(std::sync::atomic::AtomicBool::new(false));

    let result = reserve_datagram_capacity(
        DatagramCapacity {
            metrics: &metrics,
            session_metrics: &sm,
            lifecycle_closed: &closed,
            limits: &parking_limits(100, 500),
        },
        101,
        Instant::now() + Duration::from_millis(500),
        None,
        || true,
    )
    .await;

    assert_eq!(result, Err(DatagramCapacityError::QueueFull));
    assert_eq!(metrics.backpressure_wait_count.load(Ordering::Relaxed), 0);
    assert_eq!(sm.datagram_bytes_waiting.load(Ordering::Relaxed), 0);
}

#[tokio::test(flavor = "current_thread")]
async fn parked_datagram_sends_hold_at_most_the_session_budget_and_release_it() {
    let (metrics, sm) = full_session_budget(100);
    let closed = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let limits = parking_limits(100, 50);
    let deadline = Instant::now() + Duration::from_millis(50);

    let park = |bytes| {
        reserve_datagram_capacity(
            DatagramCapacity {
                metrics: &metrics,
                session_metrics: &sm,
                lifecycle_closed: &closed,
                limits: &limits,
            },
            bytes,
            deadline,
            None,
            || true,
        )
    };
    let first = park(60);
    tokio::pin!(first);
    assert!(
        timeout(Duration::from_millis(5), &mut first).await.is_err(),
        "the first send must park"
    );
    assert_eq!(sm.datagram_bytes_waiting.load(Ordering::Relaxed), 60);

    assert_eq!(park(41).await, Err(DatagramCapacityError::QueueFull));
    assert_eq!(sm.datagram_bytes_waiting.load(Ordering::Relaxed), 60);

    let (first, second) = tokio::join!(first, park(40));
    assert_eq!(first, Err(DatagramCapacityError::Timeout));
    assert_eq!(second, Err(DatagramCapacityError::Timeout));
    assert_eq!(sm.datagram_bytes_waiting.load(Ordering::Relaxed), 0);
}

/// The parked sends' budget and deadline facts, polled by hand on a paused
/// clock: awaiting one would move the clock and hide that it still waits.
#[tokio::test(start_paused = true)]
async fn parked_datagram_sends_hold_at_most_the_session_budget_and_release_it_safety() {
    use std::task::{Context, Poll, Waker};
    let (metrics, sm) = full_session_budget(100);
    let closed = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let limits = parking_limits(100, 50);
    let deadline = Instant::now() + Duration::from_millis(50);
    let waiting = || sm.datagram_bytes_waiting.load(Ordering::Relaxed);

    let park = |bytes| {
        Box::pin(reserve_datagram_capacity(
            DatagramCapacity {
                metrics: &metrics,
                session_metrics: &sm,
                lifecycle_closed: &closed,
                limits: &limits,
            },
            bytes,
            deadline,
            None,
            || true,
        ))
    };
    let mut cx = Context::from_waker(Waker::noop());
    let mut first = park(60);
    assert_eq!(first.as_mut().poll(&mut cx), Poll::Pending);
    assert_eq!(waiting(), 60);

    assert_eq!(
        park(41).as_mut().poll(&mut cx),
        Poll::Ready(Err(DatagramCapacityError::QueueFull)),
        "41 more would pass the session budget"
    );
    assert_eq!(waiting(), 60, "a refused send leaves no charge");

    let mut second = park(40);
    assert_eq!(second.as_mut().poll(&mut cx), Poll::Pending);
    assert_eq!(waiting(), 100);

    tokio::time::advance(Duration::from_millis(49)).await;
    assert_eq!(first.as_mut().poll(&mut cx), Poll::Pending);
    assert_eq!(second.as_mut().poll(&mut cx), Poll::Pending);
    assert_eq!(waiting(), 100, "both wait until the deadline");

    tokio::time::advance(Duration::from_millis(2)).await;
    assert_eq!(
        first.as_mut().poll(&mut cx),
        Poll::Ready(Err(DatagramCapacityError::Timeout))
    );
    assert_eq!(waiting(), 40, "a timed out send gives its bytes back");
    assert_eq!(
        second.as_mut().poll(&mut cx),
        Poll::Ready(Err(DatagramCapacityError::Timeout))
    );
    assert_eq!(waiting(), 0);
    assert!(sm.datagram_send_line.is_empty());
}

/// Five 25-byte sends made in order against a full 100-byte session: the
/// waiting-bytes cap refuses the fifth at its call, and the four parked
/// ones take freed budget in call order even though their futures first
/// run in reverse.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn parked_datagram_sends_take_budget_in_call_order_and_the_cap_refuses_the_last_call() {
    let (metrics, sm) = full_session_budget(100);
    let closed = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let limits = parking_limits(100, 2_000);
    let deadline = Instant::now() + Duration::from_secs(2);

    let places: Vec<_> = (0..5).map(|_| SendLinePlace::join(&sm)).collect();
    let charged: Vec<_> = places.iter().map(|place| place.charge(25, 100)).collect();
    assert_eq!(
        charged,
        [
            Ok(()),
            Ok(()),
            Ok(()),
            Ok(()),
            Err(DatagramCapacityError::QueueFull)
        ]
    );
    let mut places: Vec<_> = places.into_iter().take(4).map(Some).collect();

    let order = Arc::new(StdMutex::new(Vec::new()));
    let mut sends = Vec::new();
    for call in (0..4).rev() {
        let place = places[call].take().expect("place");
        let (metrics, sm, closed, limits, order) = (
            Arc::clone(&metrics),
            Arc::clone(&sm),
            Arc::clone(&closed),
            limits.clone(),
            Arc::clone(&order),
        );
        let observed = metrics.clone();
        sends.push(tokio::spawn(async move {
            let reserved = reserve_datagram_capacity(
                DatagramCapacity {
                    metrics: &metrics,
                    session_metrics: &sm,
                    lifecycle_closed: &closed,
                    limits: &limits,
                },
                25,
                deadline,
                Some(&place),
                || true,
            )
            .await;
            if reserved.is_ok() {
                order.lock().unwrap().push(call + 1);
                // The quinn send is synchronous; the reservation goes back
                // straight after it, before the place leaves the line.
                metrics.release_datagram_capacity(&sm, 25);
            }
            drop(place);
            reserved
        }));
        await_backpressure_waiter(observed, sends.len() as u64)
            .await
            .expect("each send must park before spawning the previous call");
    }
    assert!(order.lock().unwrap().is_empty(), "nothing has budget yet");
    metrics.release_datagram_capacity(&sm, 25);
    for send in sends {
        let outcome = timeout(Duration::from_secs(3), send)
            .await
            .expect("bounded")
            .expect("task");
        assert_eq!(outcome, Ok(()));
    }
    assert_eq!(*order.lock().unwrap(), vec![1, 2, 3, 4]);
    assert!(sm.datagram_send_line.is_empty());
    assert_eq!(sm.datagram_bytes_waiting.load(Ordering::Relaxed), 0);
}

#[tokio::test(flavor = "current_thread")]
async fn parked_datagram_send_releases_its_waiting_bytes_once_it_reserves() {
    let (metrics, sm) = full_session_budget(100);
    let closed = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let limits = parking_limits(100, 500);

    let send = reserve_datagram_capacity(
        DatagramCapacity {
            metrics: &metrics,
            session_metrics: &sm,
            lifecycle_closed: &closed,
            limits: &limits,
        },
        60,
        Instant::now() + Duration::from_millis(500),
        None,
        || true,
    );
    tokio::pin!(send);
    assert!(timeout(Duration::from_millis(5), &mut send).await.is_err());
    assert_eq!(sm.datagram_bytes_waiting.load(Ordering::Relaxed), 60);

    metrics.release_datagram_capacity(&sm, 100);
    assert_eq!(
        timeout(Duration::from_millis(200), send)
            .await
            .expect("woken"),
        Ok(())
    );
    assert_eq!(sm.datagram_bytes_waiting.load(Ordering::Relaxed), 0);
    assert_eq!(sm.queued_bytes.load(Ordering::Relaxed), 60);
}

#[tokio::test(flavor = "current_thread")]
async fn datagram_backpressure_unrelated_server_release_does_not_release_waiter() {
    let owner_a = Arc::new(ServerMetrics::default());
    let owner_a_sm = Arc::new(SessionMetrics::default());
    reserve(&owner_a, &owner_a_sm, SESSION_MAX);

    let owner_a_waiter = tokio::spawn(wait_for_datagram_backpressure_slot(
        Arc::clone(&owner_a),
        Arc::clone(&owner_a_sm),
        1,
        Instant::now() + Duration::from_millis(500),
        Arc::new(std::sync::atomic::AtomicBool::new(false)),
    ));
    await_backpressure_waiter(Arc::clone(&owner_a), 1)
        .await
        .expect("owner A waiter must reach the parked state");
    tokio::task::yield_now().await;
    assert_eq!(owner_a.backpressure_wait_count.load(Ordering::Relaxed), 1);

    let owner_b = Arc::new(ServerMetrics::default());
    let owner_b_sm = Arc::new(SessionMetrics::default());
    reserve(&owner_b, &owner_b_sm, 1);
    owner_b.release_datagram_capacity(&owner_b_sm, 1);

    tokio::time::sleep(Duration::from_millis(25)).await;
    assert!(
        !owner_a_waiter.is_finished(),
        "an unrelated server release must not let owner A's waiter through"
    );

    owner_a.release_datagram_capacity(&owner_a_sm, SESSION_MAX);
    timeout(Duration::from_millis(100), owner_a_waiter)
        .await
        .expect("the owning server release must wake its waiter")
        .expect("owner A waiter must not panic")
        .expect("owner A waiter must reserve capacity");
    owner_a.release_datagram_capacity(&owner_a_sm, 1);

    assert_eq!(owner_a.queued_bytes_global.load(Ordering::Relaxed), 0);
    assert_eq!(owner_a_sm.queued_bytes.load(Ordering::Relaxed), 0);
    assert_eq!(owner_b.queued_bytes_global.load(Ordering::Relaxed), 0);
    assert_eq!(owner_b_sm.queued_bytes.load(Ordering::Relaxed), 0);
}

#[test]
fn unknown_session_has_no_datagram_read_state() {
    assert!(
        for_tests()
            .get_datagram_read_state("missing-read-state")
            .is_none()
    );
}

// The read-side lifecycle wait gets its own notifier on purpose:
// `release_datagram_capacity` fires the capacity notifier on every send, so
// sharing it would wake a parked reader proportionally to the send rate on
// the exact hot path the batch read exists to speed up.
#[tokio::test]
async fn close_funnel_wires_dedicated_datagram_lifecycle_notify() {
    with_registry_pair(async |_sender, receiver| {
        let id = "registry-close-funnel";
        let owner = u64::MAX - 738;
        let InsertedSession {
            session_metrics: metrics,
            ..
        } = for_tests().insert(
            id.into(),
            owner,
            receiver,
            Arc::new(ServerMetrics::default()),
            crate::limits::Limits::default(),
            crate::session_registry::Arrival::Ordinary,
        );
        let DatagramReadState {
            closed,
            closed_notify: notify,
            ..
        } = for_tests().get_datagram_read_state(id).unwrap();
        assert_eq!(for_tests().owner_quic_aggregate(owner).sessions, 1);
        assert_eq!(for_tests().owner_quic_aggregate(owner + 1).sessions, 0);
        assert!(Arc::ptr_eq(&closed, &metrics.lifecycle.flag()));
        assert!(Arc::ptr_eq(&notify, &metrics.lifecycle.notifier()));
        let woken = notify.notified();
        tokio::pin!(woken);
        assert!(!is_ready(woken.as_mut()));
        metrics.capacity_notify.notify_waiters();
        assert!(!is_ready(woken.as_mut()));
        assert!(!closed.load(Ordering::Acquire));
        for_tests().close_session(id, 0, "done");
        assert!(is_ready(woken.as_mut()));
        assert!(closed.load(Ordering::Acquire));
        assert!(for_tests().get_datagram_read_state(id).is_none());
        assert_eq!(for_tests().owner_quic_aggregate(owner).sessions, 0);
        for_tests().remove(id);
    })
    .await;
}

fn is_ready(fut: std::pin::Pin<&mut tokio::sync::futures::Notified<'_>>) -> bool {
    use std::future::Future;
    let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
    fut.poll(&mut cx).is_ready()
}

#[test]
fn a_close_flush_wait_scales_with_the_round_trip_and_is_capped() {
    use super::closing::flush_wait;
    use std::time::Duration;
    assert_eq!(flush_wait(Duration::ZERO), Duration::from_millis(25));
    assert_eq!(
        flush_wait(Duration::from_millis(1)),
        Duration::from_millis(27)
    );
    assert_eq!(
        flush_wait(Duration::from_millis(200)),
        Duration::from_millis(425)
    );
    assert_eq!(flush_wait(Duration::from_secs(10)), Duration::from_secs(3));
}

#[test]
fn send_line_cancellation_preserves_fifo_charges_and_wakes_only_on_head_change() {
    for order in [
        [0, 1, 2],
        [0, 2, 1],
        [1, 0, 2],
        [1, 2, 0],
        [2, 0, 1],
        [2, 1, 0],
    ] {
        let sm = Arc::new(SessionMetrics::default());
        let mut places = [1, 2, 4].map(|bytes| {
            let place = SendLinePlace::join(&sm);
            assert_eq!(place.charge(bytes, 7), Ok(()));
            Some(place)
        });
        let extra = SendLinePlace::join(&sm);
        for (bytes, cap) in [(1, 7), (u64::MAX, u64::MAX)] {
            assert_eq!(
                extra.charge(bytes, cap),
                Err(DatagramCapacityError::QueueFull)
            );
            assert_eq!(sm.datagram_bytes_waiting.load(Ordering::Relaxed), 7);
        }
        drop(extra);
        let mut remaining = vec![0usize, 1, 2];
        for index in order {
            assert!(!sm.datagram_send_line.is_empty());
            for &i in &remaining {
                assert_eq!(places[i].as_ref().unwrap().is_front(), i == remaining[0]);
            }
            let head = index == remaining[0];
            let mut waits = [(); 2].map(|_| Box::pin(sm.capacity_notify.notified()));
            for wait in &mut waits {
                assert!(!wait.as_mut().enable());
            }
            drop(places[index].take());
            for mut wait in waits {
                assert_eq!(is_ready(wait.as_mut()), head);
            }
            remaining.retain(|&i| i != index);
            assert_eq!(
                sm.datagram_bytes_waiting.load(Ordering::Relaxed),
                remaining.iter().map(|&i| 1u64 << i).sum::<u64>()
            );
        }
        assert!(sm.datagram_send_line.is_empty());
    }
}

// Hold a waiter off the executor until both the notification and deadline
// can be ready on the same poll. The absolute deadline still governs.
async fn check_parked_release(ms: u64, close: bool, expected: Result<(), DatagramCapacityError>) {
    use std::future::Future;
    use std::task::{Context, Poll, Waker};
    let (metrics, sm) = full_session_budget(100);
    let closed = Arc::new(AtomicBool::new(false));
    let limits = parking_limits(100, 100);
    let deadline = Instant::now() + Duration::from_millis(100);
    let place = SendLinePlace::join(&sm);
    {
        let mut send = std::pin::pin!(reserve_datagram_capacity(
            DatagramCapacity {
                metrics: &metrics,
                session_metrics: &sm,
                lifecycle_closed: &closed,
                limits: &limits
            },
            1,
            deadline,
            Some(&place),
            || true
        ));
        let mut cx = Context::from_waker(Waker::noop());
        assert_eq!(send.as_mut().poll(&mut cx), Poll::Pending);
        assert_eq!(sm.datagram_bytes_waiting.load(Ordering::Acquire), 1);
        tokio::time::advance(Duration::from_millis(ms)).await;
        closed.store(close, Ordering::Release);
        metrics.release_datagram_capacity(&sm, 100);
        assert_eq!(
            send.as_mut().poll(&mut cx),
            Poll::Ready(expected),
            "parked release at {ms}ms must respect the absolute deadline"
        );
    }
    drop(place);
    assert_eq!(metrics.backpressure_wait_count.load(Ordering::Acquire), 1);
    assert_eq!(
        metrics.backpressure_timeout_count.load(Ordering::Acquire),
        u64::from(expected == Err(DatagramCapacityError::Timeout))
    );
    assert_eq!(sm.datagram_bytes_waiting.load(Ordering::Acquire), 0);
    assert!(sm.datagram_send_line.is_empty());
    assert_eq!(
        sm.queued_bytes.load(Ordering::Acquire),
        u64::from(expected.is_ok())
    );
    assert_eq!(
        metrics.queued_bytes_global.load(Ordering::Acquire),
        u64::from(expected.is_ok())
    );
    if expected.is_ok() {
        metrics.release_datagram_capacity(&sm, 1);
    }
}

#[tokio::test(start_paused = true)]
async fn parked_release_obeys_the_deadline_even_when_both_are_ready() {
    check_parked_release(99, false, Ok(())).await;
    check_parked_release(100, false, Err(DatagramCapacityError::Timeout)).await;
    check_parked_release(101, false, Err(DatagramCapacityError::Timeout)).await;
    check_parked_release(100, true, Err(DatagramCapacityError::Closed)).await;
}

#[tokio::test(start_paused = true)]
async fn exhausted_batch_deadline_still_permits_immediate_capacity() {
    let (metrics, sm) = full_session_budget(100);
    let closed = Arc::new(AtomicBool::new(false));
    let limits = parking_limits(100, 100);
    let place = SendLinePlace::join(&sm);
    let expired = Instant::now();
    tokio::time::advance(Duration::from_millis(1)).await;
    metrics.release_datagram_capacity(&sm, 100);
    let reserve = |bytes| {
        reserve_datagram_capacity(
            DatagramCapacity {
                metrics: &metrics,
                session_metrics: &sm,
                lifecycle_closed: &closed,
                limits: &limits,
            },
            bytes,
            expired,
            Some(&place),
            || true,
        )
    };
    let start = Instant::now();
    assert_eq!(
        timeout(Duration::from_millis(1), reserve(100)).await,
        Ok(Ok(())),
        "an immediate batch element may use available credit"
    );
    assert_eq!(metrics.backpressure_wait_count.load(Ordering::Acquire), 0);
    assert_eq!(
        timeout(Duration::from_millis(1), reserve(1)).await,
        Ok(Err(DatagramCapacityError::Timeout))
    );
    assert_eq!(start.elapsed(), Duration::ZERO);
    assert_eq!(metrics.backpressure_wait_count.load(Ordering::Acquire), 1);
    assert_eq!(
        metrics.backpressure_timeout_count.load(Ordering::Acquire),
        1
    );
    drop(place);
    assert_eq!(sm.datagram_bytes_waiting.load(Ordering::Acquire), 0);
    metrics.release_datagram_capacity(&sm, 100);
}

#[tokio::test]
async fn single_send_wait_starts_at_call_even_for_zero_bytes() {
    use crate::session::begin_datagram_send;
    with_registry_pair(async |_sender, receiver| {
        let id = "deadline-before-first-poll";
        let metrics = Arc::new(ServerMetrics::default());
        let InsertedSession {
            session_metrics: sm,
            ..
        } = for_tests().insert(
            id.into(),
            u64::MAX - 873,
            receiver,
            Arc::clone(&metrics),
            parking_limits(100, 100),
            crate::session_registry::Arrival::Ordinary,
        );
        tokio::time::pause();
        // An earlier ticket blocks even an empty datagram without consuming
        // byte credit. There is no first poll until after the earlier ticket leaves.
        let prior = SendLinePlace::join(&sm);
        let empty = begin_datagram_send(for_tests(), id, b"");
        assert_eq!(
            metrics.backpressure_wait_count.load(Ordering::Acquire),
            1,
            "a zero-byte send behind a predecessor counts at the call"
        );
        tokio::time::advance(Duration::from_millis(101)).await;
        drop(prior);
        let result = timeout(Duration::from_millis(1), empty.finish(b""))
            .await
            .expect("expired send returned on its first poll");
        assert_eq!(
            result.as_ref().err().map(|err| err.to_string()).as_deref(),
            Some("E_BACKPRESSURE_TIMEOUT"),
            "an expired zero-byte send must not take released credit"
        );
        assert_eq!(metrics.datagrams_out.load(Ordering::Acquire), 0);
        assert_eq!(
            metrics.backpressure_timeout_count.load(Ordering::Acquire),
            1
        );
        assert_eq!(metrics.backpressure_wait_count.load(Ordering::Acquire), 1);
        assert!(sm.datagram_send_line.is_empty());

        reserve(&metrics, &sm, 100);
        let waiting = begin_datagram_send(for_tests(), id, b"x");
        assert_eq!(metrics.backpressure_wait_count.load(Ordering::Acquire), 2);
        let refused = begin_datagram_send(for_tests(), id, &[1; 100]);
        let error = timeout(Duration::from_millis(1), refused.finish(&[1; 100]))
            .await
            .unwrap()
            .unwrap_err();
        assert_eq!(error.to_string(), "E_QUEUE_FULL");
        assert_eq!(metrics.backpressure_wait_count.load(Ordering::Acquire), 2);
        tokio::time::advance(Duration::from_millis(99)).await;
        metrics.release_datagram_capacity(&sm, 100);
        timeout(Duration::from_millis(1), waiting.finish(b"x"))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(metrics.datagrams_out.load(Ordering::Acquire), 1);
        assert_eq!(metrics.backpressure_wait_count.load(Ordering::Acquire), 2);
        assert_eq!(
            metrics.backpressure_timeout_count.load(Ordering::Acquire),
            1
        );
        assert_eq!(sm.datagram_bytes_waiting.load(Ordering::Acquire), 0);
        assert_eq!(sm.queued_bytes.load(Ordering::Acquire), 0);
        assert_eq!(metrics.queued_bytes_global.load(Ordering::Acquire), 0);
        assert!(sm.datagram_send_line.is_empty());
        tokio::time::resume();
        for_tests().remove(id);
    })
    .await;
}

/// Receive-side stream budget charging the same global counter as datagrams.
fn stream_budget(metrics: &Arc<ServerMetrics>) -> crate::client_stream::StreamBudget {
    use crate::client_stream::{BudgetDirection, StreamBudget};
    StreamBudget {
        server_metrics: Arc::clone(metrics),
        session_metrics: Arc::default(),
        stream_queued: Arc::default(),
        max_global: 1 << 30,
        max_session: 2 * SESSION_MAX,
        max_stream: SESSION_MAX,
        capacity_notify: StreamBudget::new_notify(),
        direction: BudgetDirection::Receive,
        backpressure_timeout_ms: 1,
        client_log: None,
    }
}

type ParkedSend =
    std::pin::Pin<Box<dyn std::future::Future<Output = std::result::Result<(), &'static str>>>>;

/// A datagram send of `SESSION_MAX` bytes on its own session.
fn other_session_send(metrics: &Arc<ServerMetrics>) -> ParkedSend {
    Box::pin(wait_for_datagram_backpressure_slot(
        Arc::clone(metrics),
        Arc::default(),
        SESSION_MAX,
        Instant::now() + Duration::from_secs(60),
        Arc::default(),
    ))
}

async fn goes_out(what: &str, send: ParkedSend) {
    let sent = timeout(Duration::from_secs(1), send).await;
    assert_eq!(sent.map_err(|_| "still parked"), Ok(Ok(())), "{what}");
}

/// Releasing stream bytes frees the global budget datagrams wait on too.
#[tokio::test]
async fn a_stream_release_wakes_a_datagram_send_parked_on_the_global_budget() {
    let metrics = Arc::new(ServerMetrics::default());
    let budget = stream_budget(&metrics);
    let rest = GLOBAL_MAX - SESSION_MAX;
    assert!(metrics.try_reserve_queued_bytes(rest, GLOBAL_MAX));
    assert!(budget.try_reserve(SESSION_MAX));
    let mut send = other_session_send(&metrics);
    assert!(
        poll_now(&mut send).is_pending(),
        "the global budget is full"
    );
    budget.release(SESSION_MAX);
    goes_out("after the stream released", send).await;
}

fn poll_now<F: std::future::Future + Unpin>(future: &mut F) -> std::task::Poll<F::Output> {
    let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
    std::pin::Pin::new(future).poll(&mut cx)
}

/// A send its own session holds no longer hears the server-wide wake, so a
/// stream release on that session has to wake it through the session.
#[tokio::test]
async fn a_stream_release_wakes_a_send_held_by_its_own_session() {
    let metrics = Arc::new(ServerMetrics::default());
    let budget = stream_budget(&metrics);
    assert!(budget.try_reserve(SESSION_MAX));
    let sm = Arc::clone(&budget.session_metrics);
    let mut send: ParkedSend = Box::pin(wait_for_datagram_backpressure_slot(
        Arc::clone(&metrics),
        Arc::clone(&sm),
        1,
        Instant::now() + Duration::from_secs(60),
        Arc::default(),
    ));
    assert!(poll_now(&mut send).is_pending(), "the session is full");
    budget.release(SESSION_MAX);
    goes_out("after its session's stream released", send).await;
}

/// A reservation refused by its session gives its global charge back. A send
/// on another session that met the full global budget in between has to hear
/// that, or it waits for a release that may never come.
#[tokio::test]
async fn a_rolled_back_global_charge_wakes_the_send_it_refused() {
    use crate::server_metrics::AFTER_GLOBAL_CHARGE;
    for case in ["datagram", "stream session tier", "stream tier"] {
        let metrics = Arc::new(ServerMetrics::default());
        let rest = GLOBAL_MAX - SESSION_MAX;
        assert!(metrics.try_reserve_queued_bytes(rest, GLOBAL_MAX));
        let budget = stream_budget(&metrics);
        let (session, stream) = (
            Arc::clone(&budget.session_metrics),
            Arc::clone(&budget.stream_queued),
        );
        let parked = std::rc::Rc::new(std::cell::RefCell::new(other_session_send(&metrics)));
        let racer = std::rc::Rc::clone(&parked);
        AFTER_GLOBAL_CHARGE.set(Some(Box::new(move || {
            let tier = if case == "stream tier" {
                &*stream
            } else {
                &session.queued_bytes
            };
            tier.store(2 * SESSION_MAX, Ordering::Relaxed);
            let seen = poll_now(&mut *racer.borrow_mut());
            assert!(seen.is_pending(), "{case}: the global budget looks full");
        })));
        if case == "datagram" {
            let refused = metrics.try_reserve_queued_bytes_with_session(
                &budget.session_metrics.queued_bytes,
                SESSION_MAX,
                GLOBAL_MAX,
                SESSION_MAX,
            );
            assert!(matches!(refused, ReserveQueuedBytes::Session), "{case}");
        } else {
            assert!(!budget.try_reserve(SESSION_MAX), "{case}");
        }
        assert!(AFTER_GLOBAL_CHARGE.take().is_none(), "{case}: no race ran");
        let Ok(send) = std::rc::Rc::try_unwrap(parked) else {
            panic!("the racer is gone");
        };
        goes_out(case, send.into_inner()).await;
        let queued = metrics.queued_bytes_global.load(Ordering::Relaxed);
        assert_eq!(queued, GLOBAL_MAX, "{case}: charged once");
    }
}

/// A refusal the session or stream could give at once must not touch the
/// global budget, or every full stream would wake every parked send.
#[tokio::test]
async fn a_full_tier_is_refused_without_waking_other_sessions() {
    let metrics = Arc::new(ServerMetrics::default());
    let budget = stream_budget(&metrics);
    let mut woken = std::pin::pin!(metrics.datagram_capacity_notify.notified());
    woken.as_mut().enable();
    let session = &budget.session_metrics.queued_bytes;
    session.store(2 * SESSION_MAX, Ordering::Relaxed);
    assert!(!budget.try_reserve(1));
    let refuse = |global_max| {
        metrics.try_reserve_queued_bytes_with_session(session, 1, global_max, SESSION_MAX)
    };
    assert!(matches!(refuse(GLOBAL_MAX), ReserveQueuedBytes::Session));
    // With both budgets full the global one is still the reason given.
    assert!(matches!(refuse(0), ReserveQueuedBytes::Global));
    session.store(0, Ordering::Relaxed);
    budget.stream_queued.store(SESSION_MAX, Ordering::Relaxed);
    assert!(!budget.try_reserve(1));
    assert!(poll_now(&mut woken).is_pending(), "nobody was woken");
    assert_eq!(metrics.queued_bytes_global.load(Ordering::Relaxed), 0);
}

#[test]
fn a_server_batch_is_charged_at_entry_and_refused_past_the_cap_unless_nothing_waits() {
    let sm = Arc::new(SessionMetrics::default());
    let waiting = || sm.datagram_bytes_waiting.load(Ordering::Acquire);
    let join = |bytes| SendLinePlace::join_charged_batch(&sm, bytes, 1_000);
    let oversized = join(10_000).expect("an idle session admits an oversized batch");
    assert_eq!(waiting(), 10_000);
    assert!(
        matches!(join(1), Err(DatagramCapacityError::QueueFull)),
        "nothing more while an oversized batch waits"
    );
    oversized.uncharge(4_000);
    assert_eq!(waiting(), 6_000, "an element gives back only its share");
    drop(oversized);
    assert_eq!(waiting(), 0, "the place gives back the rest");

    let first = join(600).expect("within the cap");
    assert!(
        matches!(join(401), Err(DatagramCapacityError::QueueFull)),
        "past the cap while one waits"
    );
    let second = join(400).expect("up to the cap");
    assert_eq!(waiting(), 1_000);
    drop((first, second));
    assert_eq!(waiting(), 0);
}

#[tokio::test(flavor = "current_thread")]
async fn each_reserved_batch_element_gives_back_only_its_own_charge() {
    let metrics = Arc::new(ServerMetrics::default());
    let sm = Arc::new(SessionMetrics::default());
    let closed = Arc::new(AtomicBool::new(false));
    let limits = parking_limits(1_000, 100);
    let place = SendLinePlace::join_charged_batch(&sm, 24, 1_000).expect("admitted");
    for left in [16, 8, 0] {
        reserve_datagram_capacity(
            DatagramCapacity {
                metrics: &metrics,
                session_metrics: &sm,
                lifecycle_closed: &closed,
                limits: &limits,
            },
            8,
            Instant::now() + Duration::from_secs(1),
            Some(&place),
            || true,
        )
        .await
        .expect("budget is free");
        assert_eq!(
            sm.datagram_bytes_waiting.load(Ordering::Acquire),
            left,
            "a reserved element moves its own bytes to the queue"
        );
    }
    metrics.release_datagram_capacity(&sm, 24);
}
