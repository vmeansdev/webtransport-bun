use super::*;
use crate::run::reap;
use std::time::Duration;
use tokio::sync::oneshot;

const TIGHT_GRACE: Duration = Duration::ZERO;
const ABORT_WAIT: Duration = Duration::from_millis(200);
const WAIT_BOUND: Duration = Duration::from_secs(5);

fn primary(overdue: usize, panicked: usize, cancelled: usize, pending: usize) -> String {
    format!(
        "load-client: incomplete tasks: overdue={overdue} panicked={panicked} cancelled={cancelled} pending={pending}"
    )
}

fn suffix_of(error: &str) -> &str {
    error
        .split_once(" | ")
        .expect("enabled diagnostics append a compact suffix")
        .1
}

async fn await_finished(handle: &tokio::task::JoinHandle<()>) {
    let until = tokio::time::Instant::now() + WAIT_BOUND;
    while !handle.is_finished() && tokio::time::Instant::now() < until {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert!(handle.is_finished(), "worker never reached finished state");
}

async fn wait_signal(rx: oneshot::Receiver<()>) {
    tokio::time::timeout(WAIT_BOUND, rx)
        .await
        .expect("bounded wait expired")
        .expect("signal sender dropped");
}

#[tokio::test]
async fn disabled_join_reports_primary_error_verbatim() {
    let stalled = tokio::spawn(async { std::future::pending::<()>().await });
    let error = reap(vec![stalled], TIGHT_GRACE, ABORT_WAIT, None)
        .await
        .expect_err("stalled task must fail the join");
    assert_eq!(error, primary(1, 0, 1, 0));
    // The switch is opt-in; a disabled run allocates no records at all.
    let var_os = std::env::var_os(JOIN_DIAGNOSTICS_ENV);
    assert_eq!(
        JoinTasks::from_env(4).is_some(),
        var_os.as_deref() == Some(std::ffi::OsStr::new("1")),
        "from_env is Some exactly when the env var equals 1"
    );
}

#[tokio::test]
async fn enabled_join_appends_suffix_to_the_actual_error() {
    let join = JoinTasks::for_test(1);
    let record = join.get(0).unwrap();
    let (tx, rx) = oneshot::channel();
    let stalled = tokio::spawn(async move {
        record.mark(CONNECT);
        tx.send(()).unwrap();
        std::future::pending::<()>().await;
    });
    wait_signal(rx).await;
    let error = reap(vec![stalled], TIGHT_GRACE, ABORT_WAIT, Some(&join))
        .await
        .expect_err("stalled task must fail the join");
    assert!(error.starts_with(&primary(1, 0, 1, 0)), "{error}");
    let suffix = suffix_of(&error);
    assert!(suffix.starts_with("joinDiag cutoffNs="), "{suffix}");
    assert!(
        suffix.contains("overdue=1 unknown=0 noRecord=0"),
        "{suffix}"
    );
    assert!(suffix.contains(" wait connect=1"), "{suffix}");
    assert!(suffix.contains("t0 connect waitedNs="), "{suffix}");
    assert!(suffix.contains("outcome=cancelled"), "{suffix}");
}

#[tokio::test]
async fn completed_tasks_stay_out_of_the_overdue_aggregate() {
    let join = JoinTasks::for_test(2);
    let quick_record = join.get(0).unwrap();
    let quick = tokio::spawn(async move {
        quick_record.mark(LAUNCH);
        quick_record.mark(WORKLOAD_END);
    });
    let stalled_record = join.get(1).unwrap();
    let (tx, rx) = oneshot::channel();
    let stalled = tokio::spawn(async move {
        stalled_record.mark(CONNECT);
        tx.send(()).unwrap();
        std::future::pending::<()>().await;
    });
    await_finished(&quick).await;
    wait_signal(rx).await;
    let error = reap(vec![quick, stalled], TIGHT_GRACE, ABORT_WAIT, Some(&join))
        .await
        .expect_err("one stalled task must fail the join");
    assert!(error.starts_with(&primary(1, 0, 1, 0)), "{error}");
    let suffix = suffix_of(&error);
    assert!(suffix.contains("overdue=1"), "{suffix}");
    assert!(suffix.contains(" wait connect=1"), "{suffix}");
    assert!(!suffix.contains(" t0 "), "{suffix}");
    // Milestone ranges cover all records, including completed ones.
    assert!(suffix.contains("range launch="), "{suffix}");
    assert!(suffix.contains("range workloadEnd="), "{suffix}");
}

#[tokio::test]
async fn panic_after_ramp_keeps_panicked_outcome() {
    let join = JoinTasks::for_test(1);
    let record = join.get(0).unwrap();
    let (tx, rx) = oneshot::channel();
    let worker = tokio::spawn(async move {
        record.mark(RAMP);
        tx.send(()).unwrap();
        panic!("injected worker panic");
    });
    await_finished(&worker).await;
    wait_signal(rx).await;
    let error = reap(vec![worker], TIGHT_GRACE, ABORT_WAIT, Some(&join))
        .await
        .expect_err("panicked worker must fail the join");
    assert!(error.starts_with(&primary(0, 1, 0, 0)), "{error}");
    let suffix = suffix_of(&error);
    assert!(suffix.contains("overdue=0"), "{suffix}");
    assert!(suffix.contains("range ramp="), "{suffix}");
}

#[tokio::test]
async fn pending_noncooperative_worker_is_classified_pending() {
    let join = JoinTasks::for_test(1);
    let record = join.get(0).unwrap();
    // Mirrors join_tests.rs: a blocking task ignores abort, so the outcome
    // must be pending; start and release are both bounded.
    let (start, ready) = tokio::sync::oneshot::channel();
    let (release, stalled) = std::sync::mpsc::channel();
    let worker = tokio::task::spawn_blocking(move || {
        record.mark(CONNECT);
        start.send(()).unwrap();
        let _ = stalled.recv_timeout(Duration::from_secs(3));
    });
    wait_signal(ready).await;
    let error = reap(vec![worker], TIGHT_GRACE, ABORT_WAIT, Some(&join))
        .await
        .expect_err("pending worker must fail the join");
    release.send(()).unwrap();
    assert!(error.starts_with(&primary(1, 0, 0, 1)), "{error}");
    assert!(suffix_of(&error).contains("outcome=pending"), "{error}");
}

#[tokio::test]
async fn unknown_phases_and_missing_records_are_counted() {
    let join = JoinTasks::for_test(1);
    let unmarked = tokio::spawn(async { std::future::pending::<()>().await });
    let extra = tokio::spawn(async { std::future::pending::<()>().await });
    let error = reap(vec![unmarked, extra], TIGHT_GRACE, ABORT_WAIT, Some(&join))
        .await
        .expect_err("both tasks are unfinished");
    assert!(error.starts_with(&primary(2, 0, 2, 0)), "{error}");
    let suffix = suffix_of(&error);
    assert!(
        suffix.contains("overdue=2 unknown=1 noRecord=1"),
        "{suffix}"
    );
    assert!(suffix.contains("t0 none"), "{suffix}");
    assert!(suffix.contains("t1 noRecord"), "{suffix}");
}

#[tokio::test]
async fn detail_lines_are_capped_but_the_aggregate_is_complete() {
    const OVERDUE: usize = 300;
    let join = JoinTasks::for_test(OVERDUE);
    // Bounded ready barrier: every task marks its phase and reports, instead
    // of guessing scheduler progress from yields.
    let ready = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let handles: Vec<_> = (0..OVERDUE)
        .map(|index| {
            let record = join.get(index).unwrap();
            let ready = std::sync::Arc::clone(&ready);
            tokio::spawn(async move {
                record.mark(SELECT_WAIT);
                ready.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                std::future::pending::<()>().await;
            })
        })
        .collect();
    let barrier = tokio::time::Instant::now() + WAIT_BOUND;
    while ready.load(std::sync::atomic::Ordering::Relaxed) < OVERDUE
        && tokio::time::Instant::now() < barrier
    {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert_eq!(
        ready.load(std::sync::atomic::Ordering::Relaxed),
        OVERDUE,
        "workers never all reached SELECT_WAIT"
    );
    let error = reap(handles, TIGHT_GRACE, ABORT_WAIT, Some(&join))
        .await
        .expect_err("every task is unfinished");
    assert!(
        error.starts_with(&primary(OVERDUE, 0, OVERDUE, 0)),
        "{error}"
    );
    let suffix = suffix_of(&error);
    assert!(suffix.contains(&format!("overdue={OVERDUE}")), "{suffix}");
    // Core aggregate covers every overdue task; only detail lines are capped.
    assert!(
        suffix.contains(&format!(" wait select_wait={OVERDUE}")),
        "{suffix}"
    );
    assert_eq!(
        suffix.matches("outcome=").count(),
        MAX_DETAIL_LINES,
        "{suffix}"
    );
    assert!(
        suffix.contains(&format!("+{} more", OVERDUE - MAX_DETAIL_LINES)),
        "{suffix}"
    );
    assert!(
        suffix.len() <= MAX_SUFFIX_BYTES,
        "suffix {} bytes",
        suffix.len()
    );
}

#[tokio::test]
async fn milestone_ranges_are_relative_and_ordered() {
    let join = JoinTasks::for_test(1);
    let record = join.get(0).unwrap();
    let (tx, rx) = oneshot::channel();
    let worker = tokio::spawn(async move {
        record.mark(LAUNCH);
        record.mark(CONNECT_READY);
        record.mark(WORKLOAD_START);
        tx.send(()).unwrap();
        std::future::pending::<()>().await;
    });
    wait_signal(rx).await;
    let error = reap(vec![worker], TIGHT_GRACE, ABORT_WAIT, Some(&join))
        .await
        .expect_err("worker is unfinished");
    let suffix = suffix_of(&error);
    for name in ["launch", "connectReady", "workloadStart"] {
        let start = suffix
            .find(&format!("range {name}="))
            .unwrap_or_else(|| panic!("missing range {name} in {suffix}"));
        let pair = suffix[start + name.len() + 7..].split(' ').next().unwrap();
        let (min, max) = pair.split_once('-').expect("range pair");
        let (min, max): (u64, u64) = (min.parse().unwrap(), max.parse().unwrap());
        assert!(min <= max, "range {name}={min}-{max}");
        let cutoff_at = suffix.find("cutoffNs=").expect("cutoffNs") + "cutoffNs=".len();
        let cutoff: u64 = suffix[cutoff_at..]
            .split(' ')
            .next()
            .unwrap()
            .parse()
            .expect("cutoffNs");
        assert!(cutoff >= max, "cutoff must follow observed milestones");
    }
    assert!(!suffix.contains("range ramp"), "{suffix}");
    assert!(!suffix.contains("range workloadEnd"), "{suffix}");
}

#[tokio::test]
async fn last_phase_wins_across_open_and_send_waits() {
    let join = JoinTasks::for_test(2);
    let uni_record = join.get(0).unwrap();
    let bi_record = join.get(1).unwrap();
    let (tx1, rx1) = oneshot::channel();
    let (tx2, rx2) = oneshot::channel();
    let uni = tokio::spawn(async move {
        uni_record.mark(UNI_OPEN);
        uni_record.mark(UNI_SEND);
        tx1.send(()).unwrap();
        std::future::pending::<()>().await;
    });
    let bi = tokio::spawn(async move {
        bi_record.mark(BIDI_OPEN);
        tx2.send(()).unwrap();
        std::future::pending::<()>().await;
    });
    wait_signal(rx1).await;
    wait_signal(rx2).await;
    let error = reap(vec![uni, bi], TIGHT_GRACE, ABORT_WAIT, Some(&join))
        .await
        .expect_err("both waits are parked");
    let suffix = suffix_of(&error);
    // open_*( )-await vs opening-await are distinguishable.
    assert!(suffix.contains(" wait uni_send=1 bidi_open=1"), "{suffix}");
    assert!(!suffix.contains("uni_open=1"), "{suffix}");
    assert!(suffix.contains("t0 uni_send"), "{suffix}");
    assert!(suffix.contains("t1 bidi_open"), "{suffix}");
}

#[tokio::test]
async fn clean_join_with_diagnostics_enabled_stays_unaltered() {
    let join = JoinTasks::for_test(1);
    let record = join.get(0).unwrap();
    let quick = tokio::spawn(async move {
        record.mark(LAUNCH);
        record.mark(WORKLOAD_END);
    });
    await_finished(&quick).await;
    reap(vec![quick], TIGHT_GRACE, ABORT_WAIT, Some(&join))
        .await
        .expect("completed join must succeed without any suffix");
}

#[test]
fn transition_recorded_after_cutoff_reports_unknown_waited() {
    // Deterministic: a phase entered strictly after the cutoff has an
    // unknown duration and must never be reported as a wrapped huge value.
    let join = JoinTasks::for_test(1);
    let waits = [Wait {
        index: 0,
        phase: SELECT_WAIT,
        entered_age_ns: 5_000,
        no_record: false,
    }];
    let s = suffix(&join, 1_000, 10, &waits, |_| "pending");
    assert!(s.contains("t0 select_wait waitedNs=unknown"), "{s}");
    assert!(!s.contains("18446744"), "{s}");
}
#[test]
fn zero_age_milestone_is_reported_and_absent_ones_are_not() {
    // A milestone recorded at age 0 is a real value and must appear; absent
    // milestones (u64::MAX sentinel) must never render a fake range.
    let join = JoinTasks::for_test(1);
    let record = join.get(0).unwrap();
    record.milestones[0].store(0, Ordering::Relaxed);
    let s = suffix(&join, 10, 1, &[], |_| "pending");
    assert!(s.contains(" range launch=0-0"), "{s}");
    assert!(!s.contains("range ramp="), "{s}");
    assert!(!s.contains("18446744"), "{s}");
}
