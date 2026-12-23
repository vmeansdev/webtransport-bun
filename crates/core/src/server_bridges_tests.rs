use crate::server::{CloseDrainTiming, wait_for_server_drain};
use crate::server_metrics::ServerMetrics;
use std::sync::Arc;
use std::time::Duration;

async fn until_unregistered(owner: u64, what: &str) {
    tokio::time::timeout(Duration::from_secs(2), async {
        while crate::engine::for_tests().bridges.registered_for(owner) != 0 {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("{what}"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_finished_bridge_leaves_the_registry() {
    let owner = u64::MAX - 0xb1;
    for _ in 0..64 {
        crate::engine::for_tests().bridges.spawn(
            crate::engine::for_tests().server_runtime(),
            owner,
            async {},
        );
    }
    until_unregistered(owner, "a finished bridge stayed registered").await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn only_the_close_abort_phase_aborts_a_parked_bridge() {
    let owner = u64::MAX - 0xb2;
    let metrics = Arc::new(ServerMetrics::default());
    let timing = CloseDrainTiming {
        grace_period: Duration::ZERO,
        abort_period: Duration::from_secs(2),
        poll_interval: Duration::from_millis(1),
        socket_release: Duration::ZERO,
    };
    crate::engine::for_tests().bridges.spawn(
        crate::engine::for_tests().server_runtime(),
        owner,
        std::future::pending(),
    );
    assert_eq!(crate::engine::for_tests().bridges.registered_for(owner), 1);

    // An idle server closes cleanly without waiting for or aborting it.
    assert_eq!(
        wait_for_server_drain(crate::engine::for_tests(), &metrics, owner, timing, &None).await,
        None
    );
    tokio::time::sleep(Duration::from_millis(20)).await;
    assert_eq!(
        crate::engine::for_tests().bridges.registered_for(owner),
        1,
        "a clean close aborted a bridge"
    );

    // A task still running at the deadline sends close into its abort phase.
    crate::spawn_tracked::spawn_tracked(
        std::sync::Arc::clone(crate::engine::for_tests()),
        Arc::clone(&metrics),
        owner,
        crate::spawn_tracked::TaskKind::Session,
        crate::panic_guard::PanicScope::LogOnly,
        std::future::pending(),
    );
    assert_eq!(
        wait_for_server_drain(crate::engine::for_tests(), &metrics, owner, timing, &None).await,
        None
    );
    until_unregistered(owner, "a parked bridge outlived the close abort phase").await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_abort_between_registration_and_spawn_still_aborts_the_bridge() {
    let owner = u64::MAX - 0xb5;
    let reservation = super::Reservation::new(&crate::engine::for_tests().bridges.slots, owner);
    assert_eq!(
        crate::engine::for_tests().bridges.abort_owner(owner),
        1,
        "a bridge whose spawner has not stored its handle yet is counted"
    );
    reservation.start(
        crate::engine::for_tests().server_runtime(),
        std::future::pending(),
    );
    until_unregistered(owner, "an abort before the handle was stored was lost").await;
}
