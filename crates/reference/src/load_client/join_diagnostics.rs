//! Opt-in bounded join diagnostics (LOAD_JOIN_DIAGNOSTICS=1).
//!
//! Each task keeps its last-observed (phase, entry-time) pair in one packed
//! atomic. The reaper captures it right before aborting each unfinished
//! handle and appends a bounded compact suffix to the primary
//! incomplete-tasks error. When disabled the diagnostic stores no records,
//! marks no phases, builds no suffix vectors and prints nothing; the disabled
//! read is not allocation-free in the strictest sense — `std::env::var_os`
//! returns a short-lived `OsString` whenever the variable is set to any
//! non-`1` value (an unset read allocates nothing) and that value is then
//! dropped. Ages are relative ns from one process-wide monotonic origin,
//! shared with launch/ready/ramp/workload timestamps.

#[cfg(test)]
#[path = "join_diagnostics_tests.rs"]
mod tests;

// Suffix rendering lives in a child module; vocabulary, caps and record
// types stay in this module and reach it through `use super::*`.
/// Distinct tag introducing the bounded submission snapshot in a
/// failed-join failure string. It appears on exactly one stderr line,
/// carries no newlines, and never appears on stdout, so a stderr-only
/// reader can locate and bound it whole.
pub(super) const SUBMIT_DIAG_TAG: &str = "submitDiag";

/// Bounded snapshot of local submission accounting as observed after the
/// deadline driver finished and cleanup ran on a failed join. It performs
/// no I/O and writes nothing, so blocked or closed stdout/stderr cannot
/// affect, delay, or split it; every field is a single counter load, so
/// there is no summation that could overflow and the line stays short.
///
/// The fields are explicit about what is and is not known at this point:
/// `sent` is local datagram submissions and includes probe submissions,
/// while `datagramOk` is successful datagram echo calls; the number of
/// probe submissions themselves is untracked, so `probesSubmitted` is
/// reported as unknown rather than inferred from the OK count;
/// `datagramsErr` and `streamsErr` are reported separately;
/// `streamsOpened` covers every opened stream and `loadStreams` only
/// stream workload opens; `skipped` includes the expired tail flushed at
/// stop, which `expired` reports separately so the two are never
/// conflated; per-lane `outstanding` is lane-local and already flushed by
/// stop, so it is reported as unknown; and because the atomics are read
/// nontransactionally while join-pending tasks may still move them,
/// `pending` is reported as unstable rather than a firm count.
pub(super) fn submit_snapshot(counters: &super::Counters) -> String {
    use std::sync::atomic::Ordering::Relaxed;
    format!(
        "{SUBMIT_DIAG_TAG} sent={} datagramOk={} probesSubmitted=unknown datagramsErr={} streamsErr={} streamsOpened={} loadStreams={} skipped={} expired={} outstanding=unknown nontransactional=1 pending=unstable maxLagNs={} maxSubmitNs={}",
        counters.datagrams_sent.load(Relaxed),
        counters.datagram_echo_ok.load(Relaxed),
        counters.datagrams_err.load(Relaxed),
        counters.streams_err.load(Relaxed),
        counters.streams_opened.load(Relaxed),
        counters.load_streams_opened.load(Relaxed),
        counters.skipped.load(Relaxed),
        counters.expired.load(Relaxed),
        counters.max_lag_ns.load(Relaxed),
        counters.max_submit_ns.load(Relaxed),
    )
}

/// On a failed join the bounded submission snapshot is appended to the
/// returned failure string (stderr only, opt-in); the primary error and
/// any cleanup suffix stay verbatim and leading. Snapshot rendering is
/// infallible, so both survive in every case.
pub(super) fn join_failure_message(
    message: String,
    counters: &super::Counters,
    join: Option<&Arc<JoinTasks>>,
) -> String {
    match join {
        Some(_) => format!("{message} | {}", submit_snapshot(counters)),
        None => message,
    }
}

#[path = "join_suffix.rs"]
mod join_suffix;
pub(super) use join_suffix::suffix;

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};

use super::latency_probe::monotonic_ns;

/// Opt-in switch. It must be present in the load-client process environment
/// itself; launcher env composition (e.g. a scale driver spreading
/// `process.env`) is not verified by this crate and no inheritance beyond the
/// child's own environment is claimed here.
pub(super) const JOIN_DIAGNOSTICS_ENV: &str = "LOAD_JOIN_DIAGNOSTICS";

const MAX_JOIN_RECORDS: usize = 4_096;
const MAX_SUFFIX_BYTES: usize = 1_600;
const MAX_DETAIL_LINES: usize = 16;

// Phase codes; token names appear in the suffix.
pub(super) const LAUNCH: u64 = 0;
pub(super) const CONNECT: u64 = 1;
pub(super) const CONNECT_READY: u64 = 2;
pub(super) const PROBE_DATAGRAM: u64 = 3;
pub(super) const RAMP: u64 = 4;
pub(super) const WORKLOAD_START: u64 = 5;
pub(super) const SELECT_WAIT: u64 = 6;
pub(super) const UNI_OPEN: u64 = 7;
pub(super) const UNI_SEND: u64 = 8;
pub(super) const BIDI_OPEN: u64 = 9;
pub(super) const BIDI_SEND: u64 = 10;
pub(super) const WRITE: u64 = 11;
pub(super) const FINISH: u64 = 12;
pub(super) const REFUSAL_CHECK: u64 = 13;
pub(super) const DIRECT_COMPLETE: u64 = 14;
pub(super) const WORKLOAD_END: u64 = 15;
pub(super) const DRAIN: u64 = 16;
pub(super) const CLOSE: u64 = 17;
// Operation phases name the whole probe step. The *_OPEN and *_OPENING
// phases describe ONLY the two await windows (conn.open_*() returning the
// opening, then opening.await resolving); the operation phase is re-marked
// immediately after the opening resolves so later awaits never inherit a
// stale open/opening attribution.
pub(super) const PROBE_UNI: u64 = 18;
pub(super) const PROBE_UNI_OPEN: u64 = 19;
pub(super) const PROBE_UNI_OPENING: u64 = 20;
pub(super) const PROBE_BIDI: u64 = 21;
pub(super) const PROBE_BIDI_OPEN: u64 = 22;
pub(super) const PROBE_BIDI_OPENING: u64 = 23;
pub(super) const PROBE_BIDI_RESET: u64 = 24;
pub(super) const PROBE_STOP_SENDING: u64 = 25;
const PHASE_NAMES: [&str; 26] = [
    "launch",
    "connect",
    "connect_ready",
    "probe_datagram",
    "ramp",
    "workload_start",
    "select_wait",
    "uni_open",
    "uni_send",
    "bidi_open",
    "bidi_send",
    "write",
    "finish",
    "refusal_check",
    "direct_complete",
    "workload_end",
    "drain",
    "close",
    "probe_uni",
    "probe_uni_open",
    "probe_uni_opening",
    "probe_bidi",
    "probe_bidi_open",
    "probe_bidi_opening",
    "probe_bidi_reset",
    "probe_stop_sending",
];
/// Sentinel for a record that was never marked.
pub(super) const NO_PHASE: u64 = u64::MAX;
const PACKED_NONE: u64 = u64::MAX;
const PHASE_MASK: u64 = 0xFF;

// Milestones stored per task relative to the origin, reported as ranges.
const MILESTONE_NAMES: [&str; 5] = [
    "launch",
    "connectReady",
    "ramp",
    "workloadStart",
    "workloadEnd",
];
fn milestone_of(phase: u64) -> Option<usize> {
    match phase {
        LAUNCH => Some(0),
        CONNECT_READY => Some(1),
        RAMP => Some(2),
        WORKLOAD_START => Some(3),
        WORKLOAD_END => Some(4),
        _ => None,
    }
}

/// One process-wide monotonic origin shared by every timestamp in the
/// diagnostic; ages are deltas from it and can be compared with each other.
fn origin_ns() -> u64 {
    static ORIGIN: OnceLock<u64> = OnceLock::new();
    *ORIGIN.get_or_init(monotonic_ns)
}

/// Current age relative to the shared origin; read once per failed reap.
pub(super) fn age_ns() -> u64 {
    // Initialize the origin before taking the time, so a plain subtraction
    // can never underflow; monotonic_ns is non-decreasing.
    let origin = origin_ns();
    monotonic_ns() - origin
}

pub(super) struct TaskJoinRecord {
    // (ageNs << 8) | phase, captured together by one relaxed store so a
    // reader never sees a phase/time pair from different transitions.
    last: AtomicU64,
    milestones: [AtomicU64; 5],
}

impl TaskJoinRecord {
    fn new() -> Self {
        Self {
            last: AtomicU64::new(PACKED_NONE),
            // u64::MAX means "not recorded"; 0 is a valid relative age.
            milestones: std::array::from_fn(|_| AtomicU64::new(u64::MAX)),
        }
    }

    /// One cheap relaxed-store pair (plus a milestone slot when the phase is
    /// a milestone); no allocation, no I/O, no locks.
    pub(super) fn mark(&self, phase: u64) {
        let age = age_ns();
        if let Some(slot) = milestone_of(phase) {
            self.milestones[slot].store(age, Ordering::Relaxed);
        }
        self.last.store((age << 8) | phase, Ordering::Relaxed);
    }

    /// Consistent (phase, entry-age) pair decoded from one atomic load.
    fn observe(&self) -> (u64, u64) {
        let packed = self.last.load(Ordering::Relaxed);
        if packed == PACKED_NONE {
            (NO_PHASE, 0)
        } else {
            (packed & PHASE_MASK, packed >> 8)
        }
    }
}

pub(super) struct JoinTasks {
    records: Vec<Arc<TaskJoinRecord>>,
}

impl JoinTasks {
    /// Returns None unless `LOAD_JOIN_DIAGNOSTICS` is exactly the literal `1`.
    /// An unset read allocates nothing; a set-but-non-`1` value makes
    /// `var_os` allocate a short-lived `OsString` that is then dropped.
    pub(super) fn from_env(expected: usize) -> Option<Arc<Self>> {
        if std::env::var_os(JOIN_DIAGNOSTICS_ENV).as_deref() != Some(std::ffi::OsStr::new("1")) {
            return None;
        }
        Some(Self::build(expected))
    }

    fn build(expected: usize) -> Arc<Self> {
        origin_ns();
        Arc::new(Self {
            records: (0..expected.min(MAX_JOIN_RECORDS))
                .map(|_| Arc::new(TaskJoinRecord::new()))
                .collect(),
        })
    }

    #[cfg(test)]
    pub(super) fn for_test(count: usize) -> Arc<Self> {
        Self::build(count)
    }

    /// Owned handle for wiring into a task (allocated once per task, not per
    /// packet).
    pub(super) fn get(&self, index: usize) -> Option<Arc<TaskJoinRecord>> {
        self.records.get(index).cloned()
    }
}

/// One overdue task as observed immediately before its abort.
pub(super) struct Wait {
    index: usize,
    phase: u64,
    entered_age_ns: u64,
    no_record: bool,
}

/// Captures (last phase, entry time) for every unfinished handle right
/// before its abort; no separate scan of all records before the abort.
pub(super) fn capture(tasks: &JoinTasks, index: usize) -> Wait {
    match tasks.records.get(index) {
        Some(record) => {
            let (phase, entered_age_ns) = record.observe();
            Wait {
                index,
                phase,
                entered_age_ns,
                no_record: false,
            }
        }
        None => Wait {
            index,
            phase: NO_PHASE,
            entered_age_ns: 0,
            no_record: true,
        },
    }
}
