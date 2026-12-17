use super::*;
#[tokio::test]
async fn reject_missing_producers_before_reporting() {
    let grace = Duration::from_secs(1);
    assert_eq!(
        reap(vec![tokio::spawn(async {})], grace, grace, None).await,
        Ok(())
    );
    let crashed = tokio::spawn(async { panic!("controlled producer panic") });
    let abandoned = tokio::spawn(std::future::pending());
    abandoned.abort();
    let err = reap(vec![crashed, abandoned], grace, grace, None).await;
    assert_eq!(
        err,
        Err("load-client: incomplete tasks: overdue=0 panicked=1 cancelled=1 pending=0".into()),
        "producer failure must invalidate statistics"
    );
}

#[tokio::test]
async fn abort_is_not_a_completed_workload() {
    let task = tokio::spawn(std::future::pending());
    let err = reap(vec![task], Duration::ZERO, Duration::from_secs(1), None).await;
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
    let err = reap(vec![handle], Duration::ZERO, Duration::from_millis(5), None).await;
    release.send(()).unwrap();
    assert_eq!(
        err,
        Err("load-client: incomplete tasks: overdue=1 panicked=0 cancelled=0 pending=1".into())
    );
}

#[tokio::test(start_paused = true)]
async fn reconnect_window_precedes_join_grace() {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(45);
    let worker = tokio::spawn(async {});
    let finish = finish_reconnect(vec![worker], deadline, None);
    tokio::pin!(finish);
    tokio::select! {
        biased;
        outcome = &mut finish => panic!("cleanup began during reconnect load: {outcome:?}"),
        _ = tokio::time::sleep(Duration::from_secs(44)) => {}
    }
    assert!(
        matches!(
            tokio::time::timeout(Duration::from_secs(2), finish).await,
            Ok(Ok(()))
        ),
        "reconnect worker must reach its full deadline before cleanup"
    );
    assert!(
        tokio::time::Instant::now() >= deadline,
        "reconnect window ended early"
    );
}
