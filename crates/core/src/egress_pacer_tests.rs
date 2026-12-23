use super::*;
use crate::session::SendRefusal;

fn cfg(pps: u64, clump: u64) -> PacerConfig {
    pacer_config(pps, Some(clump), None)
}

#[test]
fn the_interval_is_one_clump_at_the_configured_rate() {
    assert_eq!(cfg(75_000, 32).interval(), Duration::from_nanos(426_666));
    assert_eq!(cfg(1_000, 1).interval(), Duration::from_millis(1));
    // Never zero: a zero interval is a spin loop wearing a schedule's name.
    assert!(cfg(u64::MAX, 1).interval() >= Duration::from_nanos(1));
}

#[test]
fn clumps_depart_exactly_one_interval_apart() {
    let cfg = cfg(75_000, 32);
    let mut core = PacerCore::new(&cfg);
    let start = Instant::now();
    let first = core.next_txtime(start);
    assert_eq!(first, start, "an idle schedule starts now");
    for step in 1..=10u32 {
        // The wall clock advancing does not move the schedule: departures
        // are decided by the cursor, not by when the thread woke up.
        let tx = core.next_txtime(start + Duration::from_micros(step as u64 * 500));
        assert_eq!(tx, start + cfg.interval() * step);
    }
}

#[test]
fn a_schedule_carries_across_submissions_rather_than_restarting() {
    let cfg = cfg(75_000, 32);
    let mut core = PacerCore::new(&cfg);
    let start = Instant::now();
    let first = core.next_txtime(start);
    let second = core.next_txtime(start);
    assert_eq!(
        second - first,
        cfg.interval(),
        "two clumps submitted at the same instant must not depart together"
    );
}

#[test]
fn a_slightly_late_cursor_keeps_the_cadence() {
    let cfg = cfg(75_000, 32);
    let mut core = PacerCore::new(&cfg);
    let start = Instant::now();
    core.next_txtime(start);
    // One clump of lateness — inside the catch-up allowance, so the cadence
    // survives instead of restarting on every descheduled tick. Asserted on
    // this schedule's own count: the global `RESETS` moves under every
    // parallel test that stalls a schedule of its own.
    let tx = core.next_txtime(start + cfg.interval() * 2);
    assert_eq!(tx, start + cfg.interval(), "one late tick is not a reset");
    assert_eq!(core.resets, 0);
}

#[test]
fn a_cursor_past_the_horizon_restarts_instead_of_bursting() {
    if std::env::var(CHILD).as_deref() != Ok("reset") {
        run_pacer_child("reset");
        return;
    }
    let cfg = cfg(75_000, 32);
    let mut core = PacerCore::new(&cfg);
    let start = Instant::now();
    core.next_txtime(start);
    // A 13 ms stall — what the first microbench run on this branch actually
    // hit — is ~30 clumps of debt. Paying it back at once is a 1 000-packet
    // train, so the schedule drops the debt and restarts.
    let resumed = start + Duration::from_millis(13);
    let before = RESETS.load(Ordering::Relaxed);
    assert_eq!(
        core.next_txtime(resumed),
        resumed,
        "a long stall must not owe the schedule a catch-up burst"
    );
    assert_eq!(core.resets, 1);
    // No other schedule can contribute to the child process counter.
    assert_eq!(RESETS.load(Ordering::Relaxed), before + 1);
}

#[test]
fn the_jobs_target_ids_match_the_admitted_indices() {
    let _serial = SUBMIT_TESTS.lock().unwrap_or_else(|p| p.into_inner());
    // Simulate a worker holding its current clump so we can inspect the next
    // job before it is sent. Restore the process-wide queue before asserting.
    let owner = u64::MAX - 104;
    let targets = ["a", "cc", "ddd", "b", "e"].map(str::to_string);
    pacer().queue.lock().unwrap().worker = Worker::Running;
    let outcome = submit(
        crate::engine::for_tests(),
        &cfg(12, 1),
        owner,
        targets.to_vec(),
        vec![1, 2],
    );
    let (job, pending, bytes) = {
        let mut queue = pacer().queue.lock().unwrap();
        queue.worker = Worker::Stopped;
        let pending = std::mem::take(&mut queue.pending_targets);
        let bytes = std::mem::take(&mut queue.pending_bytes);
        (queue.jobs.pop_front(), pending, bytes)
    };
    let job = job.expect("a job must be queued for the three admitted targets");
    assert_eq!(job.owner_server_id, owner);
    assert_eq!(job.targets, ["a", "cc", "ddd"]);
    assert_eq!(job.payload.as_slice(), &[1, 2]);
    assert_eq!(pending, 3);
    assert_eq!(bytes, 2 + 6 + 3 * 24);
    assert_eq!(job.bytes, bytes);
    assert_eq!(outcome.sent, 3);
    assert_eq!(outcome.failed, [3, 4]);
    assert_eq!(outcome.codes, [3; 2]);
    assert_eq!(queue_totals(), (0, 0, 0));
}

/// The ring is the only thing standing between "a caller never polls" and
/// unbounded growth, so its bound, its FIFO order, its owner scoping, its
/// drop accounting and the identity that ties them together are pinned here
/// rather than inferred from a live run.
///
/// One test rather than four: the ring, `DEFERRED_FAILURES` and
/// `REPORTS_DROPPED` are process-wide, so a sibling test recording reports
/// in parallel would break any delta the others read — the same reason the
/// mark-map rules share one test.
#[test]
fn the_reports_ring_is_fifo_owner_scoped_bounded_and_accounts_for_every_failure() {
    // The submit tests release an orphaned job through `record_report`,
    // which moves `DEFERRED_FAILURES` under this test's delta; without
    // this lock the closing identity failed whenever they overlapped.
    let _serial = SUBMIT_TESTS.lock().unwrap_or_else(|p| p.into_inner());
    let failures_before = DEFERRED_FAILURES.load(Ordering::Relaxed);
    let dropped_at_start = reports_dropped();
    // Owner ids unique to this test: the ring is process-wide and the test
    // binary runs in parallel.
    let owner = 0x5eed_0001;
    let other = 0x5eed_0002;

    record_report(owner, "a", SendRefusal::SessionClosed);
    record_report(other, "not-mine", SendRefusal::SessionClosed);
    record_report(owner, "b", SendRefusal::WouldBlock);
    record_report(owner, "c", SendRefusal::QueueFull);

    // Every drain in this test adds to this, whichever owner it was for, so
    // the closing identity counts what actually left the ring.
    let mut drained = 0u64;
    let mut take = |owner: u64, max: usize| {
        let batch = drain_reports(owner, max);
        drained += batch.len() as u64;
        batch
    };

    assert_eq!(MIRROR_REPORTS_CAP, 4096);
    assert!(
        take(owner, 0).is_empty(),
        "max zero leaves live reports intact"
    );
    let first = take(owner, 2);
    assert_eq!(
        first,
        vec![("a".to_string(), 1), ("b".to_string(), 3),],
        "oldest first, another owner's entry stepped over rather than taken"
    );
    let rest = take(owner, 16);
    assert_eq!(rest.len(), 1, "max is respected, the remainder stays");
    assert_eq!(rest[0], ("c".into(), 2));
    assert!(
        take(owner, 16).is_empty(),
        "a drained ring is empty, and an empty drain is not an error"
    );

    // The other owner's entry survived every drain above.
    assert_eq!(take(other, 16), vec![("not-mine".into(), 1)]);

    // Overflow: one past capacity drops exactly one, oldest, and says so.
    let dropped_before = reports_dropped();
    for index in 0..MIRROR_REPORTS_CAP + 1 {
        record_report(owner, &format!("t{index}"), SendRefusal::SessionClosed);
    }
    assert_eq!(
        reports_dropped() - dropped_before,
        1,
        "the ring drops rather than grows, and counts what it dropped"
    );
    let survivors = take(owner, usize::MAX);
    assert_eq!(survivors.len(), MIRROR_REPORTS_CAP);
    assert_eq!(
        survivors[0].0, "t1",
        "the oldest entry is the one that goes"
    );

    for (index, (target, code)) in survivors.iter().enumerate() {
        assert_eq!(
            target,
            &format!("t{}", index + 1),
            "incorrect surviving report at {index}"
        );
        assert_eq!(*code, 1);
    }
    assert!(take(owner, 1).is_empty());
    assert_eq!(drained, 4100);
    assert_eq!(
        DEFERRED_FAILURES.load(Ordering::Relaxed) - failures_before,
        4101
    );

    // The identity every other number here rests on: a report is either
    // drained or counted as dropped, never neither. The end-to-end version
    // runs from TypeScript against a live pacer thread.
    assert_eq!(
        drained + (reports_dropped() - dropped_at_start),
        DEFERRED_FAILURES.load(Ordering::Relaxed) - failures_before,
        "a report that is neither drained nor counted as dropped is a reporting path that lies"
    );
}

#[test]
fn admission_refuses_only_the_tail_past_the_bound() {
    assert_eq!(admit_count(0, 10_000, 18_750), 10_000);
    assert_eq!(admit_count(15_000, 10_000, 18_750), 3_750);
    assert_eq!(admit_count(18_750, 10_000, 18_750), 0);
    assert_eq!(admit_count(99_999, 10, 18_750), 0);
    for (pending, bound, expected) in [(0, 4, 4), (15, 18_750, 10), (99_999, 8, 0)] {
        assert_eq!(
            admit_count(pending, 10, bound),
            expected,
            "pending {pending}"
        );
    }
}

/// Deterministic FIFO model with the real target admission rule and a
/// constant service rate. Each tick admits before draining. Timestamps
/// are zero-based millisecond buckets. This model does not simulate
/// worker clumps, scheduling pauses, socket queues or network delays.
#[derive(Debug)]
struct Replay {
    sent: u64,
    pending: u64,
    refused: u64,
    worst_completed: Duration,
}

fn replay(
    cfg: &PacerConfig,
    achieved_pps: u64,
    job: usize,
    period_ms: u64,
    seconds: u64,
) -> Replay {
    let mut queued: VecDeque<(u64, u64)> = VecDeque::new(); // (admitted at ms, targets)
    let mut pending = 0u64;
    let mut refused = 0u64;
    let mut worst_ms = 0u64;
    let mut sent_total = 0;
    let mut credit = 0;
    for ms in 0..seconds * 1_000 {
        if ms % period_ms == 0 {
            let admitted = admit_count(pending, job, cfg.max_pending()) as u64;
            refused += job as u64 - admitted;
            if admitted > 0 {
                pending += admitted;
                queued.push_back((ms, admitted));
            }
        }
        credit += achieved_pps;
        let mut budget = credit / 1000;
        credit %= 1000;
        while budget > 0 {
            let Some((admitted_at, left)) = queued.front_mut() else {
                break;
            };
            let sent = budget.min(*left);
            *left -= sent;
            budget -= sent;
            pending -= sent;
            sent_total += sent;
            worst_ms = worst_ms.max(ms - *admitted_at);
            if *left == 0 {
                queued.pop_front();
            }
        }
    }
    Replay {
        sent: sent_total,
        pending,
        refused,
        worst_completed: Duration::from_millis(worst_ms),
    }
}

#[test]
fn paced_queue_latency_depends_on_actual_service_and_arrivals() {
    let cfg = cfg(75_000, 32);
    assert_eq!(cfg.max_pending(), 18_750);

    // Last night's shape: 10 000 targets per broadcast at 5 Hz — 50 k
    // targets/s offered against a 75 k schedule.
    let fast = replay(&cfg, cfg.pps(), 10_000, 200, 60);
    assert_eq!((fast.sent, fast.pending), (3_000_000, 0));
    let refused = fast.refused;
    let worst = fast.worst_completed;
    assert_eq!(worst, Duration::from_millis(133));
    assert_eq!(refused, 0, "a drain above the offered rate refuses nothing");
    assert!(
        worst < Duration::from_millis(cfg.queue_ms()),
        "queue latency {worst:?} at the configured rate must stay under the bound"
    );

    // The third broadcast fills the queue to the 18,750-target limit.
    // The final 200 ms period serves 1,880 of those. With continuous
    // backlog the total drain is 9,400 * 60, and the final target of a
    // full queue leaves in bucket ceil(18,750 / 9.4) - 1.
    let slow = replay(&cfg, 9_400, 10_000, 200, 60);
    assert_eq!(slow.sent, 564_000, "fractional service credit was lost");
    assert_eq!(slow.pending, 16_870, "last service period backlog");
    let refused_slow = slow.refused;
    assert_eq!(refused_slow, 2_419_130);
    let worst_slow = slow.worst_completed;
    assert_eq!(worst_slow, Duration::from_millis(1994));
    assert!(
        worst_slow >= Duration::from_millis(1_800),
        "a 9.4 k drain should park targets for ~2 s, saw {worst_slow:?}"
    );
    assert!(
        refused_slow > 2_000_000,
        "slow service at this offered rate must refuse millions, saw {refused_slow}"
    );
    // No refusals alone cannot bound queue residence. This isolated
    // submission waits over two seconds at a slower constant drain.
    let sparse = replay(&cfg, 4_000, 10_000, 3_000, 3);
    assert_eq!(
        (sparse.sent, sparse.pending, sparse.refused),
        (10_000, 0, 0)
    );
    assert_eq!(sparse.worst_completed, Duration::from_millis(2499));
}

/// The other half of the answer: `queue_ms` is milliseconds *at the
/// configured rate*. Half the achieved rate is double the queue latency for
/// the same bound, which is why the windowed stats have to travel with any
/// paced number.
#[test]
fn the_queue_bound_is_a_target_count_and_only_nominally_a_duration() {
    let cfg = cfg(75_000, 32);
    let bound = cfg.max_pending();
    assert_eq!(
        bound * 1_000 / cfg.pps(),
        cfg.queue_ms(),
        "nominal by construction"
    );
    assert_eq!(
        bound * 1_000 / (cfg.pps() / 2),
        cfg.queue_ms() * 2,
        "the same bound is twice the wall time at half the achieved rate"
    );
}

#[test]
fn the_admission_bound_is_at_least_one_clump() {
    let tiny = pacer_config(10, Some(32), Some(1));
    assert_eq!(tiny.max_pending(), 32);
}

/// Serializes the tests that drive the process-wide queue through
/// [`submit`]. They either fail the spawn or simulate a running thread,
/// so no real pacer worker is started by these unit tests.
static SUBMIT_TESTS: Mutex<()> = Mutex::new(());

fn queue_totals() -> (usize, u64, u64) {
    let q = pacer().queue.lock().unwrap();
    (q.jobs.len(), q.pending_targets, q.pending_bytes)
}

#[test]
fn a_failed_spawn_admits_nothing_and_leaves_nothing_queued() {
    let _serial = SUBMIT_TESTS.lock().unwrap_or_else(|p| p.into_inner());
    FAIL_SPAWN_FOR_TESTS.store(true, Ordering::SeqCst);
    let owner = u64::MAX - 101;
    // A job a dead worker left behind: it must be released and reported.
    {
        let mut q = pacer().queue.lock().unwrap();
        q.jobs.push_back(Job {
            engine: std::sync::Arc::clone(crate::engine::for_tests()),
            owner_server_id: owner,
            targets: vec!["orphan".to_string()],
            payload: Arc::new(vec![1, 2, 3]),
            bytes: 3 + 6 + TARGET_OVERHEAD_BYTES,
        });
        q.pending_targets += 1;
        q.pending_bytes += 3 + 6 + TARGET_OVERHEAD_BYTES;
    }
    let failures_before = THREAD_START_FAILURES.load(Ordering::Relaxed);
    let targets: Vec<String> = (0..5).map(|i| format!("t{i}")).collect();
    let outcome = submit(
        crate::engine::for_tests(),
        &cfg(30_000, 32),
        owner,
        targets.clone(),
        vec![9; 16],
    );
    FAIL_SPAWN_FOR_TESTS.store(false, Ordering::SeqCst);

    assert_eq!(outcome.sent, 0, "nothing is admitted without a worker");
    assert_eq!(outcome.failed, vec![0u32, 1, 2, 3, 4]);
    // WouldBlock is the refusal code the facade surfaces as E_QUEUE_FULL.
    assert_eq!(outcome.codes, [3; 5]);
    assert_eq!(queue_totals(), (0, 0, 0));
    assert!(THREAD_START_FAILURES.load(Ordering::Relaxed) > failures_before);
    let reported = drain_reports(owner, 16);
    assert_eq!(reported.len(), 1);
    assert_eq!(reported[0], ("orphan".into(), 3));
}

/// A paced call admits the prefix that fits and refuses every later in-cap
/// index; a failed spawn refuses all of them.
#[test]
fn a_submission_admits_the_prefix_that_fits_and_a_failed_spawn_refuses_it_all() {
    let _serial = SUBMIT_TESTS.lock().unwrap_or_else(|p| p.into_inner());
    let owner = u64::MAX - 105;
    let targets: Vec<String> = (0..10).map(|i| format!("p{i}")).collect();
    // A simulated running worker, so the job stays queued for inspection.
    pacer().queue.lock().unwrap().worker = Worker::Running;
    let outcome = submit(
        crate::engine::for_tests(),
        &cfg(12, 1),
        owner,
        targets.clone(),
        vec![1],
    );
    let job = {
        let mut queue = pacer().queue.lock().unwrap();
        queue.worker = Worker::Stopped;
        queue.pending_targets = 0;
        queue.pending_bytes = 0;
        queue.jobs.pop_front()
    };
    assert_eq!(outcome.sent, 3, "paced prefix of ten with room for three");
    assert_eq!(outcome.failed, (3..10).collect::<Vec<u32>>());
    assert_eq!(outcome.codes, [3; 7]);
    let job = job.expect("the admitted prefix is queued");
    assert_eq!(job.targets, targets[..3]);
    assert_eq!(job.targets.capacity(), 3, "the refused tail is not kept");

    FAIL_SPAWN_FOR_TESTS.store(true, Ordering::SeqCst);
    let refused = submit(
        crate::engine::for_tests(),
        &cfg(12, 1),
        owner,
        targets,
        vec![1],
    );
    FAIL_SPAWN_FOR_TESTS.store(false, Ordering::SeqCst);
    assert_eq!(refused.sent, 0, "a failed spawn refuses every index");
    assert_eq!(refused.failed, (0..10).collect::<Vec<u32>>());
    assert_eq!(refused.codes, [3; 10]);
    assert_eq!(queue_totals(), (0, 0, 0));
}

/// One worker at most: a submission starts one only from `Stopped`, joins a
/// `Running` one, and admits nothing while a dead one is `Recovering`.
#[test]
fn a_submission_starts_a_worker_only_from_stopped() {
    let _serial = SUBMIT_TESTS.lock().unwrap_or_else(|p| p.into_inner());
    let owner = u64::MAX - 106;
    let worker = || pacer().queue.lock().unwrap().worker;
    let set = |state| pacer().queue.lock().unwrap().worker = state;
    // Any spawn attempt fails, so an attempt shows up as a refusal.
    FAIL_SPAWN_FOR_TESTS.store(true, Ordering::SeqCst);
    let failures = || THREAD_START_FAILURES.load(Ordering::Relaxed);
    let pair = || vec!["w0".to_string(), "w1".to_string()];

    set(Worker::Running);
    let before = failures();
    let joined = submit(
        crate::engine::for_tests(),
        &cfg(30_000, 32),
        owner,
        pair(),
        vec![1],
    );
    let joined_failures = failures() - before;
    let joined_worker = worker();
    {
        let mut queue = pacer().queue.lock().unwrap();
        queue.jobs.clear();
        queue.pending_targets = 0;
        queue.pending_bytes = 0;
    }

    set(Worker::Recovering);
    let before = failures();
    let recovering = submit(
        crate::engine::for_tests(),
        &cfg(30_000, 32),
        owner,
        pair(),
        vec![1],
    );
    let recovering_failures = failures() - before;
    let recovering_worker = worker();
    let recovering_queue = queue_totals();

    set(Worker::Stopped);
    let before = failures();
    let stopped = submit(
        crate::engine::for_tests(),
        &cfg(30_000, 32),
        owner,
        pair(),
        vec![1],
    );
    let stopped_failures = failures() - before;
    FAIL_SPAWN_FOR_TESTS.store(false, Ordering::SeqCst);

    assert_eq!(
        (joined.sent, joined_failures, joined_worker),
        (2, 0, Worker::Running),
        "a running worker takes the job without a second spawn"
    );
    assert_eq!(
        (recovering.sent, recovering_failures, recovering_worker),
        (0, 0, Worker::Recovering),
        "nothing is admitted or spawned during recovery"
    );
    assert_eq!(recovering_queue, (0, 0, 0));
    assert_eq!(
        (stopped.sent, stopped_failures, worker()),
        (0, 1, Worker::Stopped),
        "a stopped worker is started, and a failed start leaves it stopped"
    );
    assert_eq!(queue_totals(), (0, 0, 0));
}

#[test]
fn a_raw_call_past_the_cap_reports_the_tail_instead_of_panicking() {
    let _serial = SUBMIT_TESTS.lock().unwrap_or_else(|p| p.into_inner());
    FAIL_SPAWN_FOR_TESTS.store(true, Ordering::SeqCst);
    let cap = crate::datagram_mirror::DATAGRAM_MIRROR_MAX as usize;
    let targets: Vec<String> = (0..cap + 3).map(|i| format!("t{i}")).collect();
    let outcome = submit(
        crate::engine::for_tests(),
        &cfg(30_000, 32),
        u64::MAX - 102,
        targets.clone(),
        vec![0; 8],
    );
    FAIL_SPAWN_FOR_TESTS.store(false, Ordering::SeqCst);

    assert_eq!(outcome.sent, 0);
    assert_eq!(outcome.failed, (0..cap as u32 + 3).collect::<Vec<_>>());
    assert_eq!(outcome.codes.len(), cap + 3);
    let tail: Vec<u8> = outcome.codes[outcome.codes.len() - 3..].to_vec();
    assert!(
        tail.iter()
            .all(|c| *c == crate::datagram_mirror::MirrorFailure::TooManyTargets as u8)
    );
    assert_eq!(queue_totals(), (0, 0, 0));
}

#[test]
fn the_paced_mirror_counts_what_it_offers_and_hands_it_to_the_schedule() {
    let _serial = SUBMIT_TESTS.lock().unwrap_or_else(|p| p.into_inner());
    FAIL_SPAWN_FOR_TESTS.store(true, Ordering::SeqCst);
    let metrics = crate::server_metrics::ServerMetrics::default();
    let cap = crate::datagram_mirror::DATAGRAM_MIRROR_MAX as usize;
    let owner = u64::MAX - 103;
    let submits_before = SUBMITS.load(Ordering::Relaxed);

    let targets: Vec<String> = (0..cap + 3).map(|i| format!("t{i}")).collect();
    let over_cap = crate::session::send_datagram_mirror_paced_with(
        crate::engine::for_tests(),
        &cfg(30_000, 32),
        owner,
        targets.clone(),
        vec![7; 8],
        &metrics,
    );
    let pair = ["a".to_string(), "b".to_string()];
    let small = crate::session::send_datagram_mirror_paced_with(
        crate::engine::for_tests(),
        &cfg(30_000, 32),
        owner,
        pair.to_vec(),
        vec![7; 8],
        &metrics,
    );
    FAIL_SPAWN_FOR_TESTS.store(false, Ordering::SeqCst);

    assert_eq!(
        SUBMITS.load(Ordering::Relaxed) - submits_before,
        2,
        "each paced mirror is exactly one submission to the schedule"
    );
    assert_eq!(
        metrics.datagram_mirror_paced_calls.load(Ordering::Relaxed),
        2
    );
    assert_eq!(
        metrics
            .datagram_mirror_paced_targets
            .load(Ordering::Relaxed),
        (cap + 2) as u64,
        "the over-cap tail is reported, never offered, so it is not counted as offered"
    );
    assert_eq!(
        metrics.datagram_mirror_calls.load(Ordering::Relaxed),
        0,
        "the paced front door never runs the inline mirror"
    );
    assert_eq!(metrics.datagram_mirror_targets.load(Ordering::Relaxed), 0);

    // With no worker the schedule admits nothing: every in-cap target comes
    // back WouldBlock and the tail TooManyTargets, as `submit` answers.
    let would_block = 3;
    let too_many = crate::datagram_mirror::MirrorFailure::TooManyTargets as u8;
    assert_eq!(over_cap.sent, 0);
    assert_eq!(over_cap.failed, (0..cap as u32 + 3).collect::<Vec<_>>());
    assert_eq!(over_cap.codes.len(), cap + 3);
    assert!(over_cap.codes[..cap].iter().all(|c| *c == would_block));
    assert!(over_cap.codes[cap..].iter().all(|c| *c == too_many));
    assert_eq!(small.sent, 0);
    assert_eq!(small.failed, vec![0u32, 1]);
    assert_eq!(small.codes, vec![would_block, would_block]);
    assert_eq!(queue_totals(), (0, 0, 0));
}

#[test]
fn knobs_parse_in_range_and_name_the_bad_value() {
    assert_eq!(parse_knob("K", None, 1, 9), Knob::Unset);
    assert_eq!(parse_knob("K", Some(" "), 1, 9), Knob::Unset);
    assert_eq!(parse_knob("K", Some(" 7 "), 1, 9), Knob::Value(7));
    assert_eq!(
        parse_knob("WEBTRANSPORT_PACER_PPS", Some("30000pps"), 0, PPS_MAX),
        Knob::Invalid(
            "WEBTRANSPORT_PACER_PPS must be an integer 0..=1000000, got '30000pps'".into()
        )
    );
    assert!(matches!(
        parse_knob("K", Some("10"), 1, 9),
        Knob::Invalid(_)
    ));
    assert!(matches!(parse_knob("K", Some("0"), 1, 9), Knob::Invalid(_)));
}

#[test]
fn the_option_is_bounded() {
    assert!(option_config(Some(PPS_MAX), Some(64), Some(QUEUE_MS_MAX)).is_ok());
    assert!(option_config(Some(PPS_MAX + 1), None, None).is_err());
    assert!(option_config(Some(0), None, None).is_err());
    assert!(option_config(None, None, None).is_err());
    assert!(option_config(Some(1), Some(65), None).is_err());
    assert!(option_config(Some(1), None, Some(QUEUE_MS_MAX + 1)).is_err());
    // The largest admissible target-count bound is finite and small.
    let max = option_config(Some(PPS_MAX), Some(64), Some(QUEUE_MS_MAX)).unwrap();
    assert_eq!(max.max_pending(), 5_000_000);
}

#[test]
fn the_byte_cap_charges_the_payload_once_and_each_target() {
    let ids: Vec<String> = (0..10).map(|i| format!("id-{i}")).collect();
    // Room for the payload and exactly three 4-byte ids.
    assert_eq!(QUEUED_BYTES_MAX, 64 * 1024 * 1024);
    let cap = 100 + 3 * (4 + 24);
    assert_eq!(admit_by_bytes(0, 100, &ids, cap), (3, cap));
    // A payload that alone overflows admits nothing.
    assert_eq!(admit_by_bytes(0, 200, &ids, 100), (0, 0));
    // What is already queued counts.
    assert_eq!(admit_by_bytes(cap - 100, 100, &ids, cap), (0, 0));
    assert_eq!(admit_by_bytes(0, 0, &ids, QUEUED_BYTES_MAX).0, 10);
}

#[test]
fn the_option_reconciles_against_the_one_process_configuration() {
    let a = pacer_config(30_000, Some(32), None);
    assert_eq!(a, cfg(30_000, 32));
    assert_eq!(pacer_config(1, Some(999), Some(0)).clump(), CLUMP_MAX);
    assert_eq!(
        pacer_config(1, Some(0), Some(0)).queue_ms(),
        1,
        "a zero window clamps to one millisecond"
    );
    assert!(reconcile(Some(&a), &a).is_ok());
    let b = pacer_config(60_000, Some(32), None);
    let conflict = reconcile(Some(&a), &b).unwrap_err();
    assert!(conflict.contains("conflicts"), "{conflict}");
    assert!(
        reconcile(None, &a)
            .unwrap_err()
            .contains("resolved the egress pacer as off")
    );
}

const CHILD: &str = "WT_TEST_PACER_CONFIG_CHILD";

#[test]
fn the_process_configuration_and_priority_have_explicit_defaults() {
    if let Ok(mode) = std::env::var(CHILD) {
        let json = priority_json();
        assert_eq!(json.get("achieved"), Some(&serde_json::Value::Null));
        assert_eq!(json["knobMalformed"], false);
        if mode == "default" {
            assert!(config().is_none());
            assert_eq!(stats_json(None), "{}");
            assert_eq!(stats_json(Some(1)), "{}");
            assert_eq!(snapshot(), 0);
            assert_eq!(json.get("requestedNice"), Some(&serde_json::Value::Null));
            assert_eq!(
                json.get("requestedSchedRrPriority"),
                Some(&serde_json::Value::Null)
            );
        } else {
            assert_eq!(
                config().copied(),
                Some(pacer_config(30_000, Some(32), Some(250)))
            );
            if mode == "explicit" {
                assert_eq!(json["requestedNice"], -5);
                assert_eq!(json["requestedSchedRrPriority"], 31);
                // Do not launch a worker with real-time privileges.
                return;
            }
            assert_eq!(mode, "paced");
            assert_eq!(json.get("requestedNice"), Some(&serde_json::Value::Null));
            assert_eq!(
                json.get("requestedSchedRrPriority"),
                Some(&serde_json::Value::Null)
            );
        }
        // This method resolves the cached process configuration too.
        // Keep its off and on checks in this isolated child, independent
        // of a caller's WEBTRANSPORT_PACER_PPS.
        let metrics = crate::server_metrics::ServerMetrics::default();
        let outcome = crate::session::send_datagram_mirror_paced_for_owner(
            crate::engine::for_tests(),
            42,
            vec!["unknown".into()],
            b"paced".to_vec(),
            &metrics,
        );
        if mode == "default" {
            assert!(outcome.is_none(), "unconfigured mirror must be unavailable");
            assert_eq!(
                metrics.datagram_mirror_paced_calls.load(Ordering::Acquire),
                0
            );
        } else {
            let admitted = outcome.expect("configured mirror must admit");
            assert_eq!(admitted.sent, 1);
            assert!(admitted.failed.is_empty());
            assert!(admitted.codes.is_empty());
            assert_eq!(
                metrics.datagram_mirror_paced_calls.load(Ordering::Acquire),
                1
            );
            assert_eq!(
                metrics
                    .datagram_mirror_paced_targets
                    .load(Ordering::Acquire),
                1
            );
        }
        assert_eq!(metrics.datagram_mirror_calls.load(Ordering::Acquire), 0);
        return;
    }
    // Both configuration sources are memoized. Isolate their first read
    // without modifying the environment of any concurrent test.
    for mode in ["default", "explicit", "paced"] {
        run_pacer_child(mode);
    }
}

fn run_pacer_child(mode: &str) {
    let mut command = std::process::Command::new(std::env::current_exe().unwrap());
    command.env(CHILD, mode);
    for key in ["PPS", "CLUMP", "QUEUE_MS", "NICE", "SCHED"] {
        command.env_remove(format!("WEBTRANSPORT_PACER_{key}"));
    }
    if mode == "paced" {
        command.env("WEBTRANSPORT_PACER_PPS", "30000");
    } else if mode == "explicit" {
        command
            .env("WEBTRANSPORT_PACER_PPS", "30000")
            .env("WEBTRANSPORT_PACER_NICE", "-5")
            .env("WEBTRANSPORT_PACER_SCHED", "rr:31");
    }
    crate::test_support::run_exact_child(
        command,
        std::thread::current().name().unwrap(),
        Duration::from_secs(10),
    )
    .unwrap_or_else(|e| panic!("pacer configuration {mode}: {e}"));
}

#[test]
fn mark_eviction_follows_age_across_token_wrap() {
    // A private process owns the global token counter for this test.
    if std::env::var(CHILD).as_deref() != Ok("wrap") {
        run_pacer_child("wrap");
        return;
    }
    assert_eq!(MARKS_MAX, 64);
    metrics::NEXT_MARK.store(u32::MAX - 63, Ordering::Relaxed);
    let sample = |submits| Counters {
        submits,
        clumps: submits * 2,
        ..Default::default()
    };
    for n in 0..64 {
        assert_eq!(take_mark(sample(n)), u32::MAX - 63 + n as u32);
    }
    let wrapped = take_mark(sample(64));
    assert_eq!(wrapped, 1, "token zero is reserved");
    assert_eq!(read_mark(0), None);
    assert_eq!(read_mark(u32::MAX - 63), None);
    assert_eq!(read_mark(wrapped), Some(sample(64)));
    for newer in 1..=63 {
        let next = take_mark(sample(64 + newer));
        assert_eq!(next, 1 + newer as u32);
        assert_eq!(
            read_mark(wrapped),
            Some(sample(64)),
            "lost after {newer} newer marks"
        );
        assert_eq!(read_mark(next), Some(sample(64 + newer)));
    }
    assert_eq!(read_mark(u32::MAX), None);
    assert_eq!(
        read_mark(wrapped),
        Some(sample(64)),
        "reads do not consume marks"
    );
    assert_eq!(take_mark(sample(128)), 65);
    assert_eq!(read_mark(wrapped), None, "evicted by the 64th newer mark");
    assert_eq!(read_mark(2), Some(sample(65)));
}

/// Both mark rules in one test: the global mark map is shared process-wide,
/// and splitting these would let the eviction half evict the delta half's
/// token under a parallel test runner.
#[test]
fn a_mark_reads_back_as_a_delta_and_the_oldest_marks_are_evicted() {
    let open = Counters {
        submits: 10,
        clumps: 100,
        late_clumps: 3,
        ..Default::default()
    };
    let token = take_mark(open);
    assert_ne!(token, 0, "a real mark never wears the no-window token");
    assert_eq!(read_mark(token), Some(open));

    let close = Counters {
        submits: 14,
        clumps: 400,
        late_clumps: 3,
        thread_starts: 2,
        ..Default::default()
    };
    let window = close.since(open);
    assert_eq!(window.submits, 4);
    assert_eq!(window.clumps, 300);
    assert_eq!(window.late_clumps, 0, "a counter that did not move is zero");
    assert_eq!(window.thread_starts, 2);
    // The unordered relaxed loads can show a counter going backwards by one
    // increment; that must read as nothing happened, not as a wrap.
    assert_eq!(open.since(close).submits, 0);

    for _ in 0..MARKS_MAX {
        take_mark(Counters::default());
    }
    assert_eq!(
        read_mark(token),
        None,
        "a mark held past the cap is dropped rather than growing the map"
    );
}

#[test]
fn the_priority_knobs_parse_clamped_and_disclose_a_typo_instead_of_defaulting() {
    assert_eq!(parse_priority(None, None), PriorityRequest::default());

    let nice = parse_priority(Some(" -10 "), None);
    assert_eq!(nice.nice, Some(-10));
    assert!(!nice.malformed);
    assert_eq!(parse_priority(Some("-99"), None).nice, Some(-20));
    assert_eq!(parse_priority(Some("99"), None).nice, Some(19));

    let rr = parse_priority(None, Some("RR:50"));
    assert_eq!(rr.rr_priority, Some(50));
    assert!(!rr.malformed);
    assert_eq!(parse_priority(None, Some("rr:0")).rr_priority, Some(1));
    assert_eq!(parse_priority(None, Some("rr:400")).rr_priority, Some(99));

    // A typo must never read as "no priority requested": a sweep cell that
    // silently ran unprioritised would be labelled as a priority cell.
    for typo in ["fifo:50", "rr", "50", ""] {
        let bad = parse_priority(None, Some(typo));
        assert!(bad.malformed, "{typo:?} should be disclosed as malformed");
        assert_eq!(bad.rr_priority, None);
    }
    assert!(parse_priority(Some("high"), None).malformed);
}

#[test]
fn the_paced_drain_sends_every_target_once_in_order_one_clump_per_departure() {
    let cfg = cfg(200_000, 8);
    let mut core = PacerCore::new(&cfg);
    let targets: Vec<String> = (0..21).map(|i| format!("s{i}")).collect();

    // Both closures observe one run, so the recording state is shared
    // rather than split between them.
    let clumps = std::cell::RefCell::new(Vec::<Vec<String>>::new());
    let departures = std::cell::RefCell::new(Vec::<Instant>::new());
    let released = std::cell::RefCell::new(Vec::<usize>::new());
    // The schedule starts no earlier than this: the first clump's
    // departure time is `now` at the first `next_txtime` call.
    let started = Instant::now();
    drain_paced(
        &cfg,
        &mut core,
        &targets,
        |id| {
            let mut clumps = clumps.borrow_mut();
            if clumps.len() == released.borrow().len() {
                clumps.push(Vec::new());
                departures.borrow_mut().push(Instant::now());
            }
            clumps
                .last_mut()
                .expect("a clump is open")
                .push(id.to_string());
        },
        |done| released.borrow_mut().push(done),
    );

    let clumps = clumps.into_inner();
    assert_eq!(clumps.len(), 3, "21 targets at clump 8 is 8 + 8 + 5");
    assert_eq!(
        released.into_inner(),
        vec![8, 8, 5],
        "the admission bound is released clump by clump, not at job end"
    );
    assert_eq!(
        clumps.concat(),
        targets,
        "every target is sent exactly once, in the caller's order"
    );
    // Paced means never ahead of the schedule: clump k departs no earlier
    // than k intervals after the schedule began. Two clumps may still
    // leave back to back -- a clump that left late (the thread was
    // descheduled) is followed by one whose slot has already come, and
    // `next_txtime` deliberately sends that at once instead of resetting
    // the cadence (see CATCHUP_CLUMPS) -- so the gap between neighbours
    // is not a bound; that assumption made this test fail on a loaded
    // Windows runner with clumps 8.3us apart (test run 41085720203).
    for (k, departed) in departures.into_inner().into_iter().enumerate() {
        let earliest = cfg.interval() * k as u32;
        let elapsed = departed - started;
        assert!(
            elapsed >= earliest,
            "clump {k} departed {elapsed:?} after the start, ahead of its slot at {earliest:?}"
        );
    }
}

fn negligible_schedule_cost(cost: Duration, interval: Duration) -> bool {
    cost < interval / 10
}

fn spacing_on_target(mean_ns: u64, interval: Duration) -> bool {
    mean_ns >= interval.as_nanos() as u64 * 3 / 4
}

#[test]
fn smoke_schedule_has_exact_slots_and_bounded_catchup() {
    // Use fixed expectations independent of the production interval and horizon.
    let tick = Duration::from_nanos(426_666);
    let mut core = PacerCore::new(&cfg(75_000, 32));
    let start = Instant::now();
    for index in 0..2_000 {
        let due = start + tick * index;
        let jitter = Duration::from_nanos(u64::from(index % 7) * 41_000);
        assert_eq!(core.next_txtime(due + jitter), due, "clump {index}");
    }

    // At exactly two ticks late the cursor owes two overdue slots plus
    // the current one. The fourth clump must wait for the following tick.
    let wake = start + tick * 2_002;
    for index in 2_000..=2_003 {
        assert_eq!(core.next_txtime(wake), start + tick * index);
    }
    assert_eq!(core.resets, 0);
    let late = start + tick * 2_006 + Duration::from_nanos(1);
    assert_eq!(core.next_txtime(late), late);
    assert_eq!(core.next_txtime(late), late + tick);
    assert_eq!(core.resets, 1);
}

#[test]
fn smoke_schedule_thresholds_use_the_integer_nanosecond_boundaries() {
    let tick = Duration::from_nanos(426_666);
    assert!(negligible_schedule_cost(Duration::from_nanos(42_665), tick));
    assert!(!negligible_schedule_cost(
        Duration::from_nanos(42_666),
        tick
    ));
    assert!(spacing_on_target(319_999, tick));
    assert!(!spacing_on_target(319_998, tick));
}

/// Microbench: schedule overhead and achieved smoothness, no socket.
///
/// Runs the real `PacerCore` and the real `wait_until` at the target shape
/// and prints the inter-clump spacing distribution. Assertions are generous
/// on purpose — this is a measurement that must not become a flaky gate;
/// the numbers are read from `--nocapture`, not from the pass/fail.
#[test]
fn microbench_schedule_overhead_and_smoothness() {
    let cfg = cfg(75_000, 32);
    let interval = cfg.interval();
    let clumps = 2_000usize; // ~0.85 s at 75 k pps
    let mut core = PacerCore::new(&cfg);

    let mut departures = Vec::with_capacity(clumps);
    let mut schedule_cost = Duration::ZERO;
    let start = Instant::now();
    for _ in 0..clumps {
        let t0 = Instant::now();
        let txtime = core.next_txtime(t0);
        schedule_cost += t0.elapsed();
        wait_until(txtime);
        departures.push(Instant::now());
    }
    let wall = start.elapsed();

    let ordered: Vec<u64> = departures
        .windows(2)
        .map(|w| (w[1] - w[0]).as_nanos() as u64)
        .collect();
    // The property the catch-up bound buys: a stall may be paid back by at
    // most `CATCHUP_CLUMPS` tight departures before the cadence restarts.
    let tight = interval.as_nanos() as u64 / 2;
    let (mut run, mut worst_run) = (0u32, 0u32);
    for gap in &ordered {
        run = if *gap < tight { run + 1 } else { 0 };
        worst_run = worst_run.max(run);
    }
    // `CATCHUP_CLUMPS` of debt, plus the restart departure itself: after a
    // stall the schedule has to begin somewhere and `now` is the honest
    // answer, so the restart lands tight against the last debt clump. Three
    // clumps — 96 packets — not the ~468 a wall-time horizon allowed.
    let burst_bound = CATCHUP_CLUMPS + 1;
    let mut spacing = ordered.clone();
    spacing.sort_unstable();
    let pct = |p: f64| spacing[((spacing.len() - 1) as f64 * p) as usize];
    let mean = spacing.iter().sum::<u64>() / spacing.len() as u64;

    let cost_per_clump = schedule_cost / clumps as u32;
    println!(
        "pacer microbench: {clumps} clumps of {} at {} pps\n  \
         target interval {:?}, wall {:?} (achieved {:.0} pps)\n  \
         spacing ns  p1 {} p50 {} p90 {} p99 {} max {} mean {}\n  \
         longest run of tight departures {worst_run} (bound {burst_bound})\n  \
         schedule cost {:?} total, {:?}/clump\n  stats {}",
        cfg.clump(),
        cfg.pps(),
        interval,
        wall,
        (clumps * cfg.clump()) as f64 / wall.as_secs_f64(),
        pct(0.01),
        pct(0.50),
        pct(0.90),
        pct(0.99),
        spacing[spacing.len() - 1],
        mean,
        schedule_cost,
        cost_per_clump,
        stats_json(None),
    );

    // The schedule itself must be free relative to the cadence it drives.
    assert!(
        negligible_schedule_cost(cost_per_clump, interval),
        "next_txtime cost {cost_per_clump:?} is not negligible against a {interval:?} cadence"
    );
    // Mean spacing is the property that matters: the cursor, not the sleep,
    // decides the rate, so drift must not accumulate even on a loaded box.
    // One-sided — a descheduled run is *slower* than the target and that is
    // the pacer behaving, but it must never come out faster.
    assert!(
        spacing_on_target(mean, interval),
        "mean spacing {mean} ns ran ahead of the {interval:?} target"
    );
    assert!(
        worst_run <= burst_bound,
        "{worst_run} tight departures in a row is a catch-up burst, bound is {burst_bound}"
    );
}

#[test]
fn diagnostic_priority_warns_only_for_malformed_configuration() {
    if let Ok(mode) = std::env::var("WT_TEST_DIAGNOSTIC_CHILD") {
        assert_eq!(priority_json()["knobMalformed"], mode == "1");
        assert_eq!(priority_json()["knobMalformed"], mode == "1");
        return;
    }
    for enabled in [false, true] {
        let stderr = crate::test_support::diagnostic_child(enabled);
        assert_eq!(
            stderr
                .matches("WEBTRANSPORT_PACER_NICE must be an integer")
                .count(),
            usize::from(enabled)
        );
    }
}

#[cfg(target_os = "linux")]
#[test]
#[expect(
    unsafe_code,
    reason = "the test reads the thread scheduling state back through raw libc calls"
)]
fn priority_discloses_the_kernel_result_even_after_scheduler_refusal() {
    // Limit scheduling changes and the achieved snapshot to this child.
    if std::env::var(CHILD).as_deref() != Ok("readback") {
        run_pacer_child("readback");
        return;
    }
    let achieved = apply_priority(&PriorityRequest {
        // Zero is outside SCHED_RR's range, even with CAP_SYS_NICE.
        rr_priority: Some(0),
        nice: Some(-20),
        malformed: false,
    });
    *priority_achieved().lock().unwrap() = Some(achieved);
    let value = &priority_json()["achieved"];
    assert!(value["schedErrno"].as_i64().is_some_and(|e| e > 0));
    let mut param = libc::sched_param { sched_priority: 0 };
    // SAFETY: the call addresses this thread and `param` is valid writable storage.
    assert_eq!(unsafe { libc::sched_getparam(0, &mut param) }, 0);
    super::priority::clear_errno();
    // SAFETY: plain integer arguments addressing this thread; no caller memory.
    let nice = unsafe { libc::getpriority(libc::PRIO_PROCESS as _, 0) };
    assert_eq!(super::priority::errno(), 0);
    assert_eq!(value["rtPriority"], param.sched_priority);
    assert_eq!(value["nice"], nice);
    if nice != -20 {
        assert!(value["niceErrno"].as_i64().is_some_and(|e| e > 0));
    }
}

#[cfg(target_os = "linux")]
thread_local! {
    static PARAM_RESULT: std::cell::Cell<Option<(i32, i32)>> = const { std::cell::Cell::new(None) };
}

#[cfg(target_os = "linux")]
#[expect(
    unsafe_code,
    reason = "the test seam falls through to the raw libc call"
)]
pub(super) fn sched_getparam(pid: libc::pid_t, param: &mut libc::sched_param) -> i32 {
    if let Some((status, priority)) = PARAM_RESULT.take() {
        param.sched_priority = priority;
        return status;
    }
    // SAFETY: the caller supplies valid writable storage for the kernel result.
    unsafe { libc::sched_getparam(pid, param) }
}

#[cfg(target_os = "linux")]
#[test]
fn priority_uses_the_returned_parameter_only_when_the_query_succeeds() {
    if std::env::var(CHILD).as_deref() != Ok("param") {
        run_pacer_child("param");
        return;
    }
    // A failed syscall may leave unusable data in the output slot.
    for (status, written, expected) in [(0, 37, 37), (-1, 81, 0)] {
        PARAM_RESULT.set(Some((status, written)));
        let achieved = apply_priority(&PriorityRequest::default());
        *priority_achieved().lock().unwrap() = Some(achieved);
        assert_eq!(priority_json()["achieved"]["rtPriority"], expected);
    }
}

/// Replay the schedule without measuring the interpreter's execution time.
/// The native microbenchmark separately checks wall cost and achieved cadence.
#[test]
fn microbench_schedule_overhead_and_smoothness_safety() {
    let config = cfg(75_000, 32);
    let step = config.interval();
    let mut core = PacerCore::new(&config);
    let start = Instant::now();
    let mut cursor = start;
    let mut previous = start;
    let mut tight = 0;
    for i in 0..2_000 {
        // Exactly two clumps of debt must be repaid. One nanosecond
        // beyond that boundary must reset the cursor instead.
        let now = match i {
            500 => cursor + step * 2,
            501 | 502 => previous,
            1_000 => cursor + step * 2 + Duration::from_nanos(1),
            _ => cursor,
        };
        if i == 1_000 {
            cursor = now;
        }
        let scheduled = core.next_txtime(now);
        assert_eq!(scheduled, cursor);
        let departure = scheduled.max(now);
        if i > 0 {
            assert!(departure >= previous);
            if departure - previous < step / 2 {
                tight += 1;
                assert!(tight <= CATCHUP_CLUMPS + 1);
            } else {
                tight = 0;
            }
        }
        previous = departure;
        cursor += step;
    }
    assert_eq!(core.resets, 1);
    assert_eq!(previous - start, step * 2_001 + Duration::from_nanos(1));
}
