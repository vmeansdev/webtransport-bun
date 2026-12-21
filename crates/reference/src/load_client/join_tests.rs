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

#[test]
fn snapshot_absent_when_join_diagnostics_disabled() {
    let counters = Counters::default();
    let base =
        "load-client: incomplete tasks: overdue=0 panicked=0 cancelled=1 pending=1".to_string();
    assert_eq!(
        join_diagnostics::join_failure_message(base.clone(), &counters, None),
        base
    );
}

#[test]
fn submit_snapshot_zero_state_names_every_field() {
    let counters = Counters::default();
    let tasks = join_diagnostics::JoinTasks::for_test(1);
    assert_eq!(
        join_diagnostics::join_failure_message("primary".to_string(), &counters, Some(&tasks)),
        "primary | submitDiag sent=0 datagramOk=0 probesSubmitted=unknown datagramsErr=0 \
         streamsErr=0 streamsOpened=0 loadStreams=0 skipped=0 expired=0 outstanding=unknown \
         nontransactional=1 pending=unstable maxLagNs=0 maxSubmitNs=0"
    );
}

#[test]
fn submit_snapshot_includes_probes_in_sent_and_separates_workload_and_expired_tail() {
    // `sent` is local datagram submissions and includes probe
    // submissions; `datagramOk` counts only successful datagram echo
    // calls, so unrelated stream probe counters never fold into it and
    // nothing is summed. The actual probe submission count is untracked,
    // hence unknown. `loadStreams` reports stream workload opens only,
    // and `expired` reports the stop-flushed tail separately even though
    // `skipped` already contains it. Max schedule lag and max submission
    // time are reported apart from each other.
    let counters = Counters::default();
    counters.datagrams_sent.store(57, Ordering::Relaxed);
    counters.datagram_echo_ok.store(3, Ordering::Relaxed);
    counters.datagrams_err.store(5, Ordering::Relaxed);
    counters.streams_err.store(2, Ordering::Relaxed);
    counters.uni_echo_ok.store(9, Ordering::Relaxed);
    counters.bidi_echo_ok.store(8, Ordering::Relaxed);
    counters.stream_reset_ok.store(7, Ordering::Relaxed);
    counters.stop_sending_ok.store(6, Ordering::Relaxed);
    counters.streams_opened.store(13, Ordering::Relaxed);
    counters.load_streams_opened.store(31, Ordering::Relaxed);
    counters.skipped.store(100, Ordering::Relaxed);
    counters.expired.store(20, Ordering::Relaxed);
    counters.max_lag_ns.store(4444, Ordering::Relaxed);
    counters.max_submit_ns.store(111, Ordering::Relaxed);
    let tasks = join_diagnostics::JoinTasks::for_test(1);
    assert_eq!(
        join_diagnostics::join_failure_message("primary".to_string(), &counters, Some(&tasks)),
        "primary | submitDiag sent=57 datagramOk=3 probesSubmitted=unknown datagramsErr=5 \
         streamsErr=2 streamsOpened=13 loadStreams=31 skipped=100 expired=20 \
         outstanding=unknown nontransactional=1 pending=unstable maxLagNs=4444 maxSubmitNs=111"
    );
}

#[test]
fn submit_snapshot_reports_outstanding_unknown_and_pending_unstable() {
    // Lane outstanding is flushed and unobservable after the driver
    // finished; the atomics are read nontransactionally while join-pending
    // tasks may still move them, so a firm pending count would lie. Error
    // counters arrive separately, and probe submissions stay unknown even
    // though the datagram OK count is known.
    let counters = Counters::default();
    counters.datagrams_err.store(3, Ordering::Relaxed);
    counters.sessions_err.store(2, Ordering::Relaxed);
    counters.datagram_echo_ok.store(4, Ordering::Relaxed);
    let snapshot = join_diagnostics::submit_snapshot(&counters);
    assert!(snapshot.contains("datagramsErr=3"), "{snapshot}");
    assert!(snapshot.contains("streamsErr=0"), "{snapshot}");
    assert!(snapshot.contains("datagramOk=4"), "{snapshot}");
    assert!(snapshot.contains("probesSubmitted=unknown"), "{snapshot}");
    assert!(snapshot.contains("outstanding=unknown"), "{snapshot}");
    assert!(snapshot.contains("nontransactional=1"), "{snapshot}");
    assert!(snapshot.contains("pending=unstable"), "{snapshot}");
}

#[test]
fn submit_snapshot_ignores_soak_config_and_stays_single_line() {
    // The snapshot performs no I/O: identical counters yield identical
    // bytes whether or not the stdout-writing soak path is configured,
    // and the rendering is one single line. Nothing here exercises real
    // blocked or closed pipes.
    let plain = Counters::default();
    let with_output = Counters {
        soak: Some(stats::SoakStats::default()),
        ..Counters::default()
    };
    assert_eq!(
        join_diagnostics::submit_snapshot(&plain),
        join_diagnostics::submit_snapshot(&with_output)
    );
    assert!(!join_diagnostics::submit_snapshot(&plain).contains('\n'));
}

#[test]
fn cleanup_failure_keeps_primary_error_and_cleanup_suffix_before_snapshot() {
    let counters = Counters::default();
    let tasks = join_diagnostics::JoinTasks::for_test(1);
    let message = join_diagnostics::join_failure_message(
        "load-client: incomplete tasks: overdue=0 panicked=0 cancelled=1 pending=2 | cleanup: \
         load-client: deadline finish failed: load clock panicked"
            .to_string(),
        &counters,
        Some(&tasks),
    );
    assert!(
        message.starts_with(
            "load-client: incomplete tasks: overdue=0 panicked=0 cancelled=1 pending=2 | \
             cleanup: load-client: deadline finish failed: load clock panicked | submitDiag "
        ),
        "{message}"
    );
    assert!(message.ends_with("maxSubmitNs=0"), "{message}");
}
