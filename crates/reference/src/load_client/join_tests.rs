use super::*;
#[tokio::test]
async fn reject_missing_producers_before_reporting() {
    let grace = Duration::from_secs(1);
    assert_eq!(
        reap(vec![tokio::spawn(async {})], grace, grace).await,
        Ok(())
    );
    let crashed = tokio::spawn(async { panic!("controlled producer panic") });
    let abandoned = tokio::spawn(std::future::pending());
    abandoned.abort();
    let err = reap(vec![crashed, abandoned], grace, grace).await;
    assert_eq!(
        err,
        Err("load-client: incomplete tasks: overdue=0 panicked=1 cancelled=1 pending=0".into()),
        "producer failure must invalidate statistics"
    );
}

#[tokio::test]
async fn abort_is_not_a_completed_workload() {
    let task = tokio::spawn(std::future::pending());
    let err = reap(vec![task], Duration::ZERO, Duration::from_secs(1)).await;
    assert_eq!(
        err,
        Err("load-client: incomplete tasks: overdue=1 panicked=0 cancelled=1 pending=0".into())
    );
}

#[tokio::test]
async fn noncooperative_worker_is_counted_even_if_abort_cannot_stop_it() {
    let (start, ready) = tokio::sync::oneshot::channel();
    let (release, stalled) = std::sync::mpsc::channel();
    let handle = tokio::task::spawn_blocking(move || {
        start.send(()).unwrap();
        let _ = stalled.recv_timeout(Duration::from_secs(3));
    });
    tokio::time::timeout(Duration::from_secs(1), ready)
        .await
        .unwrap()
        .unwrap();
    let err = reap(vec![handle], Duration::ZERO, Duration::from_millis(5)).await;
    release.send(()).unwrap();
    assert_eq!(
        err,
        Err("load-client: incomplete tasks: overdue=1 panicked=0 cancelled=0 pending=1".into())
    );
}
