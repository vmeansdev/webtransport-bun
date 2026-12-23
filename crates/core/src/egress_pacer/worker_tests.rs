use super::*;

#[test]
fn idle_exit_and_guard_drop_leave_the_correct_worker_running() {
    if std::env::var_os("WT_TEST_DIAGNOSTIC_CHILD").is_none() {
        crate::test_support::diagnostic_child(false);
        return;
    }
    let set = |worker| pacer().queue.lock().unwrap().worker = worker;
    set(Worker::Running);
    // The retiring worker may have a successor by the time its guard drops.
    drop(ExitGuard {
        clean: true,
        active: None,
        completed: 0,
    });
    assert_eq!(pacer().queue.lock().unwrap().worker, Worker::Running);
    drop(ExitGuard::default());
    assert_eq!(pacer().queue.lock().unwrap().worker, Worker::Stopped);
    set(Worker::Running);
    let (done, receiver) = std::sync::mpsc::channel();
    let start = Instant::now();
    std::thread::spawn(move || {
        let reason = run(pacer_config(1000, Some(1), Some(10)));
        done.send(reason).unwrap();
    });
    assert_eq!(IDLE_EXIT, Duration::from_secs(5));
    let reason = receiver
        .recv_timeout(Duration::from_secs(8))
        .expect("pacer failed to exit on idle");
    let elapsed = start.elapsed();
    assert_eq!(reason, WorkerExit::Idle, "pacer exit after {elapsed:?}");
    assert!(
        elapsed >= Duration::from_secs(5),
        "pacer {reason:?} after {elapsed:?}"
    );
    assert_eq!(pacer().queue.lock().unwrap().worker, Worker::Stopped);
}

#[test]
fn only_a_clump_departing_beyond_slack_increments_lateness() {
    if std::env::var_os("WT_TEST_DIAGNOSTIC_CHILD").is_none() {
        crate::test_support::diagnostic_child(false);
        return;
    }
    record_clump(Instant::now() + Duration::from_secs(30));
    assert_eq!(LATE_CLUMPS.load(Ordering::Relaxed), 0);
    record_clump(Instant::now() - Duration::from_millis(100));
    assert_eq!(LATE_CLUMPS.load(Ordering::Relaxed), 1);
    assert_eq!(CLUMPS.load(Ordering::Relaxed), 2);
}

#[test]
fn idle_retirement_requires_an_expired_wait_and_an_empty_queue() {
    let mut queue = super::super::core::Queue::default();
    let start = Instant::now();
    let deadline = start + IDLE_EXIT;
    // Mutation 231 requires this exact expiry diagnostic before other boundaries.
    assert_eq!(
        idle_wait(deadline, deadline, &queue),
        None,
        "empty worker retires on timeout"
    );
    // Simulate notifications and an early reported OS timeout. The wait
    // result cannot influence retirement, only the monotonic clock can.
    for ms in [0, 1, 100, 4998, 4999] {
        assert_eq!(
            idle_wait(deadline, start + Duration::from_millis(ms), &queue),
            Some(Duration::from_millis(5000 - ms))
        );
    }
    assert_eq!(
        idle_wait(deadline, deadline + Duration::from_nanos(1), &queue),
        None
    );
    assert!(
        should_retire(true, &queue),
        "empty worker retires on timeout"
    );
    assert!(
        !should_retire(false, &queue),
        "spurious wake keeps the worker"
    );
    queue.jobs.push_back(Job {
        engine: std::sync::Arc::clone(crate::engine::for_tests()),
        owner_server_id: 1,
        targets: vec!["peer".into()],
        payload: Arc::new(vec![1]),
        bytes: 5,
    });
    assert_eq!(idle_wait(deadline, deadline, &queue), Some(Duration::ZERO));
    assert!(
        !should_retire(true, &queue),
        "work arriving at timeout must be drained"
    );
    assert!(
        !should_retire(false, &queue),
        "notified worker must drain the job"
    );
    queue.jobs.pop_front().unwrap();
    let finished = deadline + Duration::from_secs(1);
    assert_eq!(
        idle_wait(finished + IDLE_EXIT, finished, &queue),
        Some(Duration::from_secs(5))
    );
}

#[test]
fn panic_releases_full_queue_and_reports_only_unfinished_targets() {
    if std::env::var_os("WT_TEST_DIAGNOSTIC_CHILD").is_none() {
        crate::test_support::diagnostic_child(false);
        return;
    }
    let cfg = pacer_config(5000, Some(2), Some(1));
    let q = &pacer().queue;
    q.lock().unwrap().worker = Worker::Recovering;
    let during = submit(
        crate::engine::for_tests(),
        &cfg,
        70,
        vec!["late".into()],
        vec![9],
    );
    assert_eq!(during.codes, [3], "admission during cleanup");
    assert!(q.lock().unwrap().jobs.is_empty());
    q.lock().unwrap().worker = Worker::Running;
    let ids = ["done1", "done2", "done3", "failed", "tail"].map(String::from);
    assert_eq!(
        submit(crate::engine::for_tests(), &cfg, 71, ids.to_vec(), vec![1]).sent,
        5
    );
    let mut seen = Vec::new();
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        run_with(cfg, |_, id| {
            seen.push(id.to_owned());
            if id == "failed" {
                // Three completed, only the first clump released. Refill
                // those two positions from another owner before unwinding.
                assert_eq!(
                    submit(
                        crate::engine::for_tests(),
                        &cfg,
                        72,
                        vec!["queued1".into(), "queued2".into()],
                        vec![2]
                    )
                    .sent,
                    2
                );
                assert_eq!(q.lock().unwrap().pending_targets, 5);
                panic!("injected send failure");
            }
        })
    }));
    assert_eq!(
        result.unwrap_err().downcast_ref::<&str>(),
        Some(&"injected send failure")
    );
    assert_eq!(seen, ["done1", "done2", "done3", "failed"]);
    {
        let queue = q.lock().unwrap();
        assert_eq!(queue.pending_targets, 0, "abandoned target charge");
        assert_eq!(queue.pending_bytes, 0, "abandoned byte charge");
        assert!(queue.jobs.is_empty());
        assert_eq!(queue.worker, Worker::Stopped);
    }
    assert_eq!(
        drain_reports(71, 10),
        [("failed".into(), 3), ("tail".into(), 3)],
        "partial clump reporting"
    );
    assert_eq!(
        drain_reports(72, 10),
        [("queued1".into(), 3), ("queued2".into(), 3)],
        "waiting owner reporting"
    );
    assert_eq!(DEFERRED_FAILURES.load(Ordering::Relaxed), 4);
    assert_eq!(
        submit(crate::engine::for_tests(), &cfg, 73, ids.to_vec(), vec![3]).sent,
        5
    );
    let deadline = Instant::now() + Duration::from_secs(3);
    while q.lock().unwrap().pending_bytes != 0 {
        assert!(
            Instant::now() < deadline,
            "replacement worker failed to drain"
        );
        std::thread::sleep(Duration::from_millis(1));
    }
    assert_eq!(THREAD_STARTS.load(Ordering::Relaxed), 1);
    assert_eq!(drain_reports(73, 10), ids.map(|id| (id, 1)));
}
