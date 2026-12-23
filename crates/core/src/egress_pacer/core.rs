//! Pure pacing schedule state and shared queue container.

use super::*;

/// The schedule, with no thread, no socket and no clock of its own.
///
/// Every timing decision the pacer makes is this one function, so the schedule
/// can be tested by feeding it instants.
#[derive(Debug)]
pub(crate) struct PacerCore {
    interval: Duration,
    horizon: Duration,
    cursor: Option<Instant>,
    /// Resets this schedule made. The process-wide `RESETS` counter is what
    /// the stats report; this per-instance count is what a test can assert
    /// exactly, since `RESETS` is shared with every test running in parallel.
    pub(super) resets: u64,
}

impl PacerCore {
    pub(crate) fn new(cfg: &PacerConfig) -> Self {
        let interval = cfg.interval();
        Self {
            interval,
            horizon: interval * CATCHUP_CLUMPS,
            cursor: None,
            resets: 0,
        }
    }

    /// Departure time for the next clump, advancing the cursor by one interval.
    ///
    /// The cursor carries across calls and across submissions, which is what
    /// makes two overlapping broadcasts interleave on one schedule instead of
    /// each starting a fresh train.
    pub(crate) fn next_txtime(&mut self, now: Instant) -> Instant {
        let tx = match self.cursor {
            // Ahead of now, or behind it by less than the horizon: keep the
            // schedule. Slightly-behind means "send at once and carry on", not
            // "reset", or a single descheduled tick would restart the cadence.
            Some(cursor) if cursor + self.horizon >= now => cursor,
            _ => {
                if self.cursor.is_some() {
                    self.resets += 1;
                    RESETS.fetch_add(1, Ordering::Relaxed);
                }
                now
            }
        };
        self.cursor = Some(tx + self.interval);
        tx
    }
}

/// Sleep until `txtime`, coarsely then precisely.
pub(super) fn wait_until(txtime: Instant) {
    let now = Instant::now();
    if txtime <= now {
        return;
    }
    let remaining = txtime - now;
    if remaining > SPIN_SLACK {
        std::thread::sleep(remaining - SPIN_SLACK);
    }
    while Instant::now() < txtime {
        std::hint::spin_loop();
    }
}

pub(super) struct Job {
    pub(super) engine: crate::engine::EngineRef,
    pub(super) owner_server_id: u64,
    pub(super) targets: Vec<String>,
    /// One copy of the payload for the whole fan-out, exactly as the inline
    /// path holds one — `Arc` only because the job outlives the JS call.
    pub(super) payload: Arc<Vec<u8>>,
    /// What this job charges against [`QUEUED_BYTES_MAX`]; released when the
    /// pacer thread has finished it.
    pub(super) bytes: u64,
}

/// The pacer thread's lifecycle. At most one worker exists: `submit` starts
/// one only from `Stopped`, the idle exit returns `Running` to `Stopped`, and
/// [`ExitGuard`](super::worker) moves a dying worker `Running -> Recovering ->
/// Stopped`. Nothing is admitted while `Recovering`.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(super) enum Worker {
    #[default]
    Stopped,
    Running,
    Recovering,
}

#[derive(Default)]
pub(super) struct Queue {
    pub(super) jobs: VecDeque<Job>,
    pub(super) pending_targets: u64,
    pub(super) pending_bytes: u64,
    pub(super) worker: Worker,
}

pub(super) struct Pacer {
    pub(super) queue: Mutex<Queue>,
    pub(super) wake: Condvar,
}

pub(super) fn pacer() -> &'static Pacer {
    static PACER: OnceLock<Pacer> = OnceLock::new();
    PACER.get_or_init(|| Pacer {
        queue: Mutex::new(Queue::default()),
        wake: Condvar::new(),
    })
}
