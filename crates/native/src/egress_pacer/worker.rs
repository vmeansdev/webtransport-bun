//! Egress pacer submission entry point and background pacing thread.

use super::*;
use crate::engine::EngineRef;

/// Hand a fan-out to the schedule instead of running it inline.
///
/// The envelope's `sent` field means **admitted to the schedule** here, which is
/// why nothing above this reports it under that name: the paced binding reads it
/// as `admitted`. Per-target transport failures happen later, on the pacer
/// thread, and land in the reports ring and in `deferredFailures`.
pub(crate) fn submit(
    engine: &EngineRef,
    cfg: &PacerConfig,
    owner_server_id: u64,
    targets: Vec<String>,
    payload: Vec<u8>,
) -> MirrorOutcome {
    SUBMITS.fetch_add(1, Ordering::Relaxed);
    let offered = targets.len();
    let in_cap = crate::datagram_mirror::split_at_cap(offered);
    let pacer = pacer();

    let (admitted, orphans) = {
        let mut queue = match pacer.queue.lock() {
            Ok(queue) => queue,
            // A poisoned pacer must not take the broadcast down: refuse
            // everything and let the caller fall back per target.
            // Exception (E3): permanent by design. Poison is never cleared, so
            // a pacer that panicked under its lock never paces again in this
            // process (see ExitGuard). Rev2 3.9 kept the refusal: a panic in
            // `submit` itself poisons the lock while a worker may still be
            // running, and clearing it then could start a second cursor.
            // Expires if the pacer gains a supervised restart.
            Err(_) => return crate::datagram_mirror::fan_out(offered, |_| Err(WouldBlock)),
        };
        let by_count = if queue.worker == Worker::Recovering {
            0
        } else {
            admit_count(queue.pending_targets, in_cap, cfg.max_pending())
        };
        let (room, job_bytes) = admit_by_bytes(
            queue.pending_bytes,
            payload.len(),
            &targets[..by_count],
            QUEUED_BYTES_MAX,
        );
        // Admission is always a prefix, so the count is the whole decision.
        let mut admitted = room;
        let mut orphans = Vec::new();
        if admitted > 0 {
            let mut accepted = targets;
            if accepted.len() > admitted {
                // The refused tail's slots are not charged, so they must not
                // stay allocated for the life of the job.
                accepted.truncate(admitted);
                accepted.shrink_to_fit();
            }
            queue.pending_targets += admitted as u64;
            queue.pending_bytes += job_bytes;
            queue.jobs.push_back(Job {
                engine: Arc::clone(engine),
                owner_server_id,
                targets: accepted,
                payload: Arc::new(payload),
                bytes: job_bytes,
            });
        }
        if queue.worker == Worker::Stopped && admitted > 0 {
            match spawn_pacer_thread(*cfg) {
                Ok(()) => {
                    queue.worker = Worker::Running;
                    THREAD_STARTS.fetch_add(1, Ordering::Relaxed);
                }
                // No worker means nothing would ever deliver or report what
                // is queued, so admission must not be claimed. Fail closed
                // without throwing from inside a synchronous N-API method:
                // this submission is rolled back and refused target by target
                // (E_QUEUE_FULL, the retry list), and any job a dead worker
                // left behind is released and reported the same way, so the
                // queue never holds bytes no thread will drain.
                Err(_) => {
                    THREAD_START_FAILURES.fetch_add(1, Ordering::Relaxed);
                    queue.jobs.pop_back();
                    queue.pending_targets -= admitted as u64;
                    queue.pending_bytes -= job_bytes;
                    orphans.extend(queue.jobs.drain(..));
                    queue.pending_targets = 0;
                    queue.pending_bytes = 0;
                    admitted = 0;
                }
            }
        }
        (admitted, orphans)
    };
    pacer.wake.notify_one();
    for job in orphans {
        for target in &job.targets {
            record_report(job.owner_server_id, target, WouldBlock);
        }
    }

    ADMITTED.fetch_add(admitted as u64, Ordering::Relaxed);
    REFUSED.fetch_add((in_cap - admitted) as u64, Ordering::Relaxed);
    // `fan_out` only asks about in-cap indices and records the over-cap tail
    // as TooManyTargets itself; `admitted` never exceeds the cap.
    crate::datagram_mirror::fan_out(offered, |index| {
        if index < admitted {
            Ok(())
        } else {
            Err(WouldBlock)
        }
    })
}

/// Test seam: make the next pacer-thread spawns fail, as an exhausted process
/// would.
#[cfg(test)]
pub(super) static FAIL_SPAWN_FOR_TESTS: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

fn spawn_pacer_thread(cfg: PacerConfig) -> std::io::Result<()> {
    #[cfg(test)]
    if FAIL_SPAWN_FOR_TESTS.load(Ordering::SeqCst) {
        return Err(std::io::Error::other("injected pacer spawn failure"));
    }
    std::thread::Builder::new()
        .name("wt-egress-pacer".to_string())
        .spawn(move || run(cfg))
        .map(|_| ())
}

mod exit;
use exit::ExitGuard;

// A submission can acquire the queue after the timeout elapsed but
// before the waiting worker reacquires the lock.
fn should_retire(timeout: bool, queue: &super::core::Queue) -> bool {
    timeout && queue.jobs.is_empty()
}

#[derive(Debug, PartialEq, Eq)]
enum WorkerExit {
    Idle,
    Poisoned,
}

fn idle_wait(deadline: Instant, now: Instant, queue: &super::core::Queue) -> Option<Duration> {
    let remaining = deadline.saturating_duration_since(now);
    (!should_retire(remaining.is_zero(), queue)).then_some(remaining)
}

/// The pacer thread: pop a job, split it into clumps, and give each clump one
/// departure time.
fn run(cfg: PacerConfig) -> WorkerExit {
    run_with(cfg, |job, id| {
        let Some(state) = job
            .engine
            .sessions
            .get_datagram_send_state_for_owner(id, job.owner_server_id)
        else {
            record_report(job.owner_server_id, id, SessionClosed);
            return;
        };
        if let Err(refusal) = crate::session::try_send_datagram_on_state(&state, &job.payload) {
            record_report(job.owner_server_id, id, refusal);
        }
    })
}

fn run_with(cfg: PacerConfig, mut send: impl FnMut(&Job, &str)) -> WorkerExit {
    let pacer = pacer();
    let mut core = PacerCore::new(&cfg);
    let mut guard = ExitGuard::default();
    // Every respawn starts at the runtime's default priority, so the request is
    // re-applied here rather than once per process.
    let achieved = apply_priority(priority_request());
    if let Ok(mut slot) = priority_achieved().lock() {
        *slot = Some(achieved);
    }
    loop {
        let job = {
            let mut queue = match pacer.queue.lock() {
                Ok(queue) => queue,
                Err(_) => return WorkerExit::Poisoned,
            };
            // Only a new idle period gets a new deadline. A platform timeout
            // or notification is a reason to check the clock, not to retire.
            let deadline = Instant::now() + IDLE_EXIT;
            loop {
                let Some(remaining) = idle_wait(deadline, Instant::now(), &queue) else {
                    queue.worker = Worker::Stopped;
                    guard.clean = true;
                    return WorkerExit::Idle;
                };
                if let Some(job) = queue.jobs.pop_front() {
                    break job;
                }
                queue = match pacer.wake.wait_timeout(queue, remaining) {
                    Ok((next, _)) => next,
                    Err(_) => return WorkerExit::Poisoned,
                };
            }
        };
        guard.completed = 0;
        let job = guard.active.insert(job);
        drain_paced(
            &cfg,
            &mut core,
            &job.targets,
            |id| {
                send(job, id);
                guard.completed += 1;
            },
            // Released clump by clump, not job by job: the bound is "how much
            // scheduled work is outstanding", and a 10 000-target job that has
            // already sent 9 000 is 1 000 targets of outstanding work. Holding
            // the whole job's count until it finished would make a 250 ms bound
            // behave like a much smaller one for exactly the fan-out sizes this
            // is for.
            |done| {
                if let Ok(mut queue) = pacer.queue.lock() {
                    queue.pending_targets = queue.pending_targets.saturating_sub(done as u64);
                }
            },
        );
        let bytes = job.bytes;
        guard.active = None;
        // The job's bytes are released whole, once nothing of it is queued.
        if let Ok(mut queue) = pacer.queue.lock() {
            queue.pending_bytes = queue.pending_bytes.saturating_sub(bytes);
        }
    }
}

/// Spread one target list over the schedule, one clump per departure time.
///
/// The send is a closure so the paced drain can be tested for its *shape* —
/// clump boundaries, ordering, spacing — without a registry, a socket or the
/// knob, which `config()` memoizes per process and so cannot be flipped inside
/// a test binary.
pub(super) fn drain_paced<F, G>(
    cfg: &PacerConfig,
    core: &mut PacerCore,
    targets: &[String],
    mut send_one: F,
    mut clump_done: G,
) where
    F: FnMut(&str),
    G: FnMut(usize),
{
    for clump in targets.chunks(cfg.clump()) {
        let txtime = core.next_txtime(Instant::now());
        wait_until(txtime);
        record_clump(txtime);
        // One clump is one burst unit: quinn coalesces at most this many
        // datagrams into one GSO super-buffer, and then the thread stops until
        // the next departure time.
        for id in clump {
            send_one(id);
        }
        clump_done(clump.len());
    }
}

fn record_clump(txtime: Instant) {
    CLUMPS.fetch_add(1, Ordering::Relaxed);
    let lateness = Instant::now().saturating_duration_since(txtime);
    if lateness > SPIN_SLACK {
        LATE_CLUMPS.fetch_add(1, Ordering::Relaxed);
    }
    let nanos = lateness.as_nanos().min(u64::MAX as u128) as u64;
    LATE_NANOS_MAX.fetch_max(nanos, Ordering::Relaxed);
    LATE_NANOS_MAX_WINDOW.fetch_max(nanos, Ordering::Relaxed);
}

#[cfg(test)]
#[path = "worker_tests.rs"]
mod lifecycle_tests;
