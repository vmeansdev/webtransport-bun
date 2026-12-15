use super::*;

#[test]
fn idle_exit_and_guard_drop_leave_the_correct_worker_running() {
    if std::env::var_os("WT_TEST_DIAGNOSTIC_CHILD").is_none() {
        crate::lib_tests::diagnostic_child(false);
        return;
    }
    let running = |value| pacer().queue.lock().unwrap().thread_running = value;
    running(true);
    // The retiring worker may have a successor by the time its guard drops.
    drop(ExitGuard { clean: true });
    assert!(pacer().queue.lock().unwrap().thread_running);
    drop(ExitGuard { clean: false });
    assert!(!pacer().queue.lock().unwrap().thread_running);
    running(true);
    let (done, receiver) = std::sync::mpsc::channel();
    let start = Instant::now();
    std::thread::spawn(move || {
        let reason = run(PacerConfig {
            pps: 1000,
            clump: 1,
            queue_ms: 10,
        });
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
    assert!(!pacer().queue.lock().unwrap().thread_running);
}

#[test]
fn only_a_clump_departing_beyond_slack_increments_lateness() {
    if std::env::var_os("WT_TEST_DIAGNOSTIC_CHILD").is_none() {
        crate::lib_tests::diagnostic_child(false);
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
