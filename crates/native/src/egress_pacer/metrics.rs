//! Egress pacer atomic counters and windowed stats snapshots.

use super::*;

pub(super) static SUBMITS: AtomicU64 = AtomicU64::new(0);
pub(super) static ADMITTED: AtomicU64 = AtomicU64::new(0);
pub(super) static REFUSED: AtomicU64 = AtomicU64::new(0);
pub(super) static CLUMPS: AtomicU64 = AtomicU64::new(0);
pub(super) static LATE_CLUMPS: AtomicU64 = AtomicU64::new(0);
pub(super) static LATE_NANOS_MAX: AtomicU64 = AtomicU64::new(0);
/// Max lateness since the most recent `snapshot()`, which zeroes it.
///
/// A separate register rather than a derived number: a maximum is not
/// invertible, so unlike every other counter here a windowed max cannot be
/// computed as the difference of two cumulative reads.
pub(super) static LATE_NANOS_MAX_WINDOW: AtomicU64 = AtomicU64::new(0);
pub(super) static RESETS: AtomicU64 = AtomicU64::new(0);
pub(super) static DEFERRED_FAILURES: AtomicU64 = AtomicU64::new(0);
pub(super) static THREAD_STARTS: AtomicU64 = AtomicU64::new(0);
pub(super) static THREAD_START_FAILURES: AtomicU64 = AtomicU64::new(0);

/// One consistent-enough read of every cumulative counter.
///
/// "Consistent enough" is the honest word: the loads are relaxed and unordered,
/// so a snapshot taken while the pacer thread is mid-clump can show `clumps`
/// incremented and `lateClumps` not yet. At a window's scale — thousands of
/// clumps — that is one clump of slop, and the alternative is a lock on the
/// send path to make a diagnostic exact.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Counters {
    pub(super) submits: u64,
    pub(super) admitted: u64,
    pub(super) refused: u64,
    pub(super) clumps: u64,
    pub(super) late_clumps: u64,
    pub(super) resets: u64,
    pub(super) deferred_failures: u64,
    /// Deferred failures whose identity the ring could not keep. Carried here so
    /// `drained + reports_dropped == deferred_failures` can be checked over a
    /// window as well as over the process.
    pub(super) reports_dropped: u64,
    pub(super) thread_starts: u64,
    pub(super) thread_start_failures: u64,
}

impl Counters {
    fn load() -> Self {
        Self {
            submits: SUBMITS.load(Ordering::Relaxed),
            admitted: ADMITTED.load(Ordering::Relaxed),
            refused: REFUSED.load(Ordering::Relaxed),
            clumps: CLUMPS.load(Ordering::Relaxed),
            late_clumps: LATE_CLUMPS.load(Ordering::Relaxed),
            resets: RESETS.load(Ordering::Relaxed),
            deferred_failures: DEFERRED_FAILURES.load(Ordering::Relaxed),
            reports_dropped: REPORTS_DROPPED.load(Ordering::Relaxed),
            thread_starts: THREAD_STARTS.load(Ordering::Relaxed),
            thread_start_failures: THREAD_START_FAILURES.load(Ordering::Relaxed),
        }
    }

    /// Counters advanced since `earlier`.
    ///
    /// Saturating: a counter that appears to have moved backwards — which the
    /// unordered loads above make possible by one increment — reports zero
    /// rather than eighteen quintillion.
    pub(super) fn since(self, earlier: Self) -> Self {
        Self {
            submits: self.submits.saturating_sub(earlier.submits),
            admitted: self.admitted.saturating_sub(earlier.admitted),
            refused: self.refused.saturating_sub(earlier.refused),
            clumps: self.clumps.saturating_sub(earlier.clumps),
            late_clumps: self.late_clumps.saturating_sub(earlier.late_clumps),
            resets: self.resets.saturating_sub(earlier.resets),
            deferred_failures: self
                .deferred_failures
                .saturating_sub(earlier.deferred_failures),
            reports_dropped: self.reports_dropped.saturating_sub(earlier.reports_dropped),
            thread_starts: self.thread_starts.saturating_sub(earlier.thread_starts),
            thread_start_failures: self
                .thread_start_failures
                .saturating_sub(earlier.thread_start_failures),
        }
    }

    fn to_json(self) -> serde_json::Value {
        json!({
            "submits": self.submits,
            "admittedTargets": self.admitted,
            "refusedTargets": self.refused,
            "clumps": self.clumps,
            "lateClumps": self.late_clumps,
            "scheduleResets": self.resets,
            "deferredFailures": self.deferred_failures,
            "mirrorReportsDropped": self.reports_dropped,
            "threadStarts": self.thread_starts,
            "threadStartFailures": self.thread_start_failures,
        })
    }
}

/// How many open snapshot marks are kept before the oldest is dropped.
///
/// A caller that takes marks and never reads them would otherwise grow this queue
/// without limit. The bench takes one per rung, so this is two orders of
/// magnitude of headroom over the intended use.
pub(super) const MARKS_MAX: usize = 64;

type MarkQueue = VecDeque<(u32, Counters)>;

fn marks() -> &'static Mutex<MarkQueue> {
    static MARKS: OnceLock<Mutex<MarkQueue>> = OnceLock::new();
    MARKS.get_or_init(|| Mutex::new(VecDeque::with_capacity(MARKS_MAX)))
}

pub(super) static NEXT_MARK: AtomicU32 = AtomicU32::new(1);

/// Open a stats window: record every counter now, and return the token that
/// reads the delta at window close. `0` means the pacer is off — there is
/// nothing to window and no token was stored.
///
/// Reading a token does not consume it, so a caller may sample the same window
/// repeatedly; the mark is released by eviction once `MARKS_MAX` newer marks
/// exist.
pub(crate) fn snapshot() -> u32 {
    if config().is_none() {
        return 0;
    }
    let counters = Counters::load();
    // Zeroed here rather than at read: the window's max belongs to the window
    // that just opened, and every clump after this point contributes to it.
    LATE_NANOS_MAX_WINDOW.store(0, Ordering::Relaxed);
    take_mark(counters)
}

/// Order snapshots by insertion, not by numeric token. After u32 wrap a
/// small token names the newest snapshot, even when the queue is full.
pub(super) fn take_mark(counters: Counters) -> u32 {
    let mut marks = marks().lock().unwrap_or_else(|poison| poison.into_inner());
    let mut token = NEXT_MARK.fetch_add(1, Ordering::Relaxed);
    if token == 0 {
        // Zero always means that the pacer was off.
        token = NEXT_MARK.fetch_add(1, Ordering::Relaxed);
    }
    if marks.len() == MARKS_MAX {
        marks.pop_front();
    }
    marks.push_back((token, counters));
    token
}

pub(super) fn read_mark(token: u32) -> Option<Counters> {
    marks()
        .lock()
        .unwrap_or_else(|poison| poison.into_inner())
        .iter()
        .find_map(|&(id, counters)| (id == token).then_some(counters))
}

/// Counters as a JSON string. `"{}"` when the knob is off.
///
/// A string rather than a typed snapshot on purpose: the prototype commits to no
/// schema, and this is read by the microbench and the cable validation, not by
/// user code.
///
/// `since` is a token from [`snapshot`]. With one, `window` carries the deltas
/// over that window beside the raw cumulative values; without one — or with a
/// token already evicted — `window` is `null` and the caller can tell the
/// difference between "no window" and "a window in which nothing happened".
///
/// `cumulative.maxLatenessUsSinceProcessStart` is exactly what its name says and
/// must not be read as a property of any window. The windowed variant lives
/// under `window.maxLatenessUsSinceSnapshot` and is measured from the most
/// recent [`snapshot`] call, whichever token that was.
pub(crate) fn stats_json(since: Option<u32>) -> String {
    let Some(cfg) = config() else {
        return "{}".to_string();
    };
    let (pending, pending_bytes) = pacer()
        .queue
        .lock()
        .map(|q| (q.pending_targets, q.pending_bytes))
        .unwrap_or((0, 0));
    let now = Counters::load();
    let window = since.and_then(|token| {
        let earlier = read_mark(token)?;
        let mut window = now.since(earlier).to_json();
        window["token"] = json!(token);
        window["maxLatenessUsSinceSnapshot"] =
            json!(LATE_NANOS_MAX_WINDOW.load(Ordering::Relaxed) / 1_000);
        Some(window)
    });
    let mut cumulative = now.to_json();
    cumulative["maxLatenessUsSinceProcessStart"] =
        json!(LATE_NANOS_MAX.load(Ordering::Relaxed) / 1_000);
    json!({
        "pps": cfg.pps(),
        "clump": cfg.clump(),
        "queueMs": cfg.queue_ms(),
        // The admission bound as the code actually holds it: a target count.
        // See `max_pending` for why the millisecond knob is nominal.
        "maxPendingTargets": cfg.max_pending(),
        "pendingTargets": pending,
        "maxPendingBytes": QUEUED_BYTES_MAX,
        "pendingBytes": pending_bytes,
        // Reports waiting to be drained, all servers in this process together.
        "pendingReports": reports_ring().lock().map(|ring| ring.len()).unwrap_or(0),
        "priority": priority_json(),
        "cumulative": cumulative,
        "window": window,
    })
    .to_string()
}
