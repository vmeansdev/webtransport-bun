use super::{EndpointCut, Task};
use crate::quic_runtime::SplitRuntime;
use crate::server::{CloseDrainTiming, ENDPOINT_LINGER, wait_for_server_drain};
use crate::server_metrics::ServerMetrics;
use crate::udp_send_batch::BatchedRuntime;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::oneshot;
use tokio::time::Instant;
use wtransport::quinn::{Runtime, TokioRuntime};

/// A driver that never ends by itself, and what learns that it was dropped.
fn endless() -> (Task, oneshot::Receiver<()>) {
    let (alive, dropped) = oneshot::channel::<()>();
    let driver = Box::pin(async move {
        let _alive = alive;
        std::future::pending().await
    });
    (driver, dropped)
}

/// How long after `since` the driver was dropped, or `None` within a minute.
async fn dropped_after(since: Instant, dropped: oneshot::Receiver<()>) -> Option<Duration> {
    let ended = tokio::time::timeout(Duration::from_secs(60), dropped).await;
    ended.ok().map(|_| since.elapsed())
}

const SECOND: Duration = Duration::from_secs(1);

#[tokio::test(start_paused = true)]
async fn an_unarmed_driver_outlives_the_arming_side() {
    let cut = EndpointCut::default();
    let (driver, dropped) = endless();
    tokio::spawn(cut.bound(driver));
    tokio::task::yield_now().await;
    drop(cut);
    assert_eq!(dropped_after(Instant::now(), dropped).await, None);
}

#[tokio::test(start_paused = true)]
async fn an_armed_deadline_holds_after_the_arming_side_is_gone() {
    let started = Instant::now();
    let cut = EndpointCut::default();
    let (driver, dropped) = endless();
    tokio::spawn(cut.bound(driver));
    tokio::task::yield_now().await;
    cut.arm(started + SECOND);
    drop(cut);
    assert_eq!(dropped_after(started, dropped).await, Some(SECOND));
}

#[tokio::test(start_paused = true)]
async fn the_earliest_deadline_wins_in_either_order() {
    for order in [[SECOND, SECOND * 3], [SECOND * 3, SECOND]] {
        let started = Instant::now();
        let cut = EndpointCut::default();
        let (driver, dropped) = endless();
        tokio::spawn(cut.bound(driver));
        for deadline in order {
            tokio::time::sleep(Duration::from_millis(1)).await;
            cut.arm(started + deadline);
        }
        assert_eq!(dropped_after(started, dropped).await, Some(SECOND));
    }
}

#[tokio::test(start_paused = true)]
async fn a_due_cut_comes_before_a_driver_that_is_always_ready() {
    let cut = EndpointCut::default();
    cut.arm(Instant::now());
    let bound = cut.bound(Box::pin(async { panic!("polled after its deadline") }));
    tokio::time::timeout(SECOND, bound).await.expect("cut");
}

#[tokio::test(start_paused = true)]
async fn a_driver_that_ends_by_itself_ends_its_task() {
    let cut = EndpointCut::default();
    tokio::time::timeout(SECOND, cut.bound(Box::pin(async {})))
        .await
        .expect("ends with its driver");
}

/// The first spawn is the endpoint driver, the next a connection driver,
/// which quinn ends itself once the endpoint is gone.
async fn assert_only_the_endpoint_driver_is_cut(runtime: &dyn Runtime, cut: &EndpointCut) {
    let (endpoint, endpoint_dropped) = endless();
    let (connection, mut connection_dropped) = endless();
    runtime.spawn(endpoint);
    runtime.spawn(connection);
    cut.arm(Instant::now());
    tokio::time::timeout(Duration::from_secs(5), endpoint_dropped)
        .await
        .expect("the endpoint driver is cut")
        .expect_err("dropped, not finished");
    let connection = tokio::time::timeout(Duration::from_millis(50), &mut connection_dropped);
    assert!(connection.await.is_err(), "a connection driver was cut");
}

#[tokio::test]
async fn the_shared_runtime_cuts_only_the_endpoint_driver() {
    let cut = Arc::<EndpointCut>::default();
    let runtime = BatchedRuntime::new(TokioRuntime, Arc::default(), Arc::clone(&cut));
    assert_only_the_endpoint_driver_is_cut(&runtime, &cut).await;
}

#[tokio::test]
async fn the_dedicated_runtime_cuts_only_the_endpoint_driver() {
    let cut = Arc::<EndpointCut>::default();
    let runtime = SplitRuntime::new(
        crate::engine::for_tests().server_runtime().clone(),
        0xc07,
        Arc::default(),
        Arc::clone(&cut),
    )
    .expect("runtime");
    assert_only_the_endpoint_driver_is_cut(&*runtime, &cut).await;
}

const TIMING: CloseDrainTiming = CloseDrainTiming::production();

/// Drains a server whose socket stays held; returns how long after the start
/// its driver was dropped, and how long close() took.
async fn drained(owner: u64, busy: bool, timing: CloseDrainTiming) -> (Duration, Duration) {
    let metrics = Arc::new(ServerMetrics::default());
    let held = Arc::new(());
    metrics.udp_socket.record_token(&held);
    let (driver, dropped) = endless();
    tokio::spawn(metrics.endpoint_cut.bound(driver));
    if busy {
        crate::spawn_tracked::spawn_tracked(
            std::sync::Arc::clone(crate::engine::for_tests()),
            Arc::clone(&metrics),
            owner,
            crate::spawn_tracked::TaskKind::Session,
            crate::panic_guard::PanicScope::LogOnly,
            std::future::pending(),
        );
    }
    let started = Instant::now();
    let watch = tokio::spawn(dropped_after(started, dropped));
    let failed =
        wait_for_server_drain(crate::engine::for_tests(), &metrics, owner, timing, &None).await;
    assert_eq!(failed, None);
    let took = started.elapsed();
    drop(metrics);
    let cut_after = watch.await.expect("join").expect("the driver was cut");
    (cut_after, took)
}

#[tokio::test(start_paused = true)]
async fn a_clean_close_returns_long_before_it_cuts_the_driver() {
    let (cut_after, took) = drained(u64::MAX - 0xec1, false, TIMING).await;
    assert_eq!(cut_after, ENDPOINT_LINGER, "the driver is cut at its limit");
    assert_eq!(
        took, TIMING.socket_release,
        "close() waits for its own limit"
    );
}

#[tokio::test(start_paused = true)]
async fn the_phase_deadline_caps_the_wait_but_never_the_cut() {
    let timing = CloseDrainTiming {
        grace_period: Duration::from_millis(120),
        ..TIMING
    };
    let (cut_after, took) = drained(u64::MAX - 0xec2, false, timing).await;
    assert_eq!(
        cut_after, ENDPOINT_LINGER,
        "the phase deadline leaves the cut alone"
    );
    assert!(
        took >= timing.grace_period && took <= timing.grace_period + TIMING.poll_interval,
        "close() took {took:?}"
    );
}

/// Real time: the aborted task has to be dropped by its own runtime.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_aborting_close_cuts_the_driver_only_after_the_limit() {
    let timing = CloseDrainTiming {
        grace_period: Duration::ZERO,
        poll_interval: Duration::from_millis(1),
        ..TIMING
    };
    let (cut_after, took) = drained(u64::MAX - 0xec3, true, timing).await;
    assert!(took < timing.socket_release, "no socket wait: {took:?}");
    assert!(cut_after >= ENDPOINT_LINGER, "cut at {cut_after:?}");
    assert!(cut_after < ENDPOINT_LINGER * 2, "cut at {cut_after:?}");
}
