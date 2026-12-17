//! Smooth egress pacing for the mirror fan-out — prototype, knob-gated, off by
//! default.
//!
//! The design and the measurements behind it are in `crates/native/docs/egress-pacer.md`.
//! In one paragraph: the fan-out loop in `session.rs` hands the kernel an
//! N-packet train in a few hundred microseconds, and the measured path sheds
//! above ~100 k pps instantaneous while taking a smooth 75 k pps whole. This
//! module spreads that train over an earliest-departure-time schedule — one
//! continuous schedule per server, one departure timestamp per clump, a clump
//! sized to be one GSO super-buffer — on a dedicated OS thread, so the JS thread
//! pays only the submission.
//!
//! Nothing here reimplements a send: the pacer thread calls the same
//! `try_send_datagram_on_state` the inline loop does.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

use serde_json::json;

use crate::datagram_mirror::MirrorOutcome;
use crate::session::SendRefusal::{SessionClosed, WouldBlock};

/// Largest clump the schedule will pace as one unit.
///
/// quinn coalesces at most 64 segments into one GSO super-buffer. A clump above
/// that spans more than one `sendmsg` and the pacer would be pacing something
/// other than the burst unit it thinks it is.
const CLUMP_MAX: usize = 64;

/// Datagrams per burst unit when `WEBTRANSPORT_PACER_CLUMP` is unset.
const CLUMP_DEFAULT: usize = 32;

/// Milliseconds of scheduled work the admission bound allows by default.
const QUEUE_MS_DEFAULT: u64 = 250;

/// Registered maximum rate. Above it the configuration is refused (option) or
/// ignored with a warning (environment): the target-count bound is
/// `pps × queueMs / 1000`, and an unbounded product is an unbounded queue.
pub(crate) const PPS_MAX: u64 = 1_000_000;

/// Registered maximum admission window, in milliseconds at the configured rate.
pub(crate) const QUEUE_MS_MAX: u64 = 5_000;

/// Byte cap on everything the schedule holds: each queued job's payload once,
/// plus every queued target id and its per-entry overhead. The pacer's own
/// documented cap (docs/OPERATIONS.md, "Egress pacer"), independent of the
/// session/global byte governors, which only see a datagram once the pacer
/// thread hands it to a session. A submission whose admitted prefix would
/// cross it is refused from that index on with `E_WOULD_BLOCK`, like the
/// target-count bound.
pub(crate) const QUEUED_BYTES_MAX: u64 = 64 * 1024 * 1024;

/// Accounted cost of one queued target beyond its id bytes (the `String`
/// header in the job's target vector).
const TARGET_OVERHEAD_BYTES: u64 = 24;

/// How many clumps of lateness the schedule will pay back at once before it
/// gives up on the debt and restarts the cadence at `now`.
///
/// Measured in clumps, not in wall time, and small. A wall-time horizon looks
/// harmless and is not: at the target shape a 200 ms horizon lets a descheduled
/// pacer settle its debt as ~468 back-to-back clumps — 15 000 packets with no
/// spacing, which is precisely the train the pacer exists to remove, arriving
/// under the name of catch-up. The first microbench run on this branch showed
/// it directly (p1 spacing 292 ns after a 13 ms stall).
///
/// The trade this makes is deliberate: a stalled pacer loses the packets it did
/// not send rather than bursting them. For a pacer the rate is a ceiling, not a
/// quota, and `scheduleResets` counts every time the choice was made.
const CATCHUP_CLUMPS: u32 = 2;

/// How long the pacer thread waits on an empty queue before exiting.
const IDLE_EXIT: Duration = Duration::from_secs(5);

/// Sleep stops this far short of a departure time and the rest is spun.
///
/// `thread::sleep` granularity is ~50–100 µs on both target platforms, which at
/// a 427 µs cadence would land directly in the inter-clump jitter the residual
/// 5 % loss was attributed to.
const SPIN_SLACK: Duration = Duration::from_micros(150);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct PacerConfig {
    pub(crate) pps: u64,
    pub(crate) clump: usize,
    pub(crate) queue_ms: u64,
}

impl PacerConfig {
    /// Datagrams the queue may hold before admission starts refusing.
    ///
    /// The knob is named in milliseconds but the bound is a **target count**,
    /// and the conversion uses the *configured* rate. So `queue_ms` is the time
    /// a full queue represents only while the pacer achieves `pps`: at half the
    /// achieved rate the same 18 750 targets are 500 ms of work, not 250. Read
    /// `queue_ms` as "milliseconds at the configured rate", and read the real
    /// queue latency off the windowed stats as `pendingTargets ÷ achieved pps`
    /// (`window.clumps × clump ÷ window seconds`).
    ///
    /// The bound is not a latency guarantee and cannot become one without
    /// timestamping admissions, which would put a clock read on the JS thread's
    /// per-target path to bound something the drain already bounds.
    fn max_pending(&self) -> u64 {
        // At least one clump, whatever the arithmetic says: a bound that admits
        // nothing would turn the knob into a black hole.
        (self.pps.saturating_mul(self.queue_ms) / 1_000).max(self.clump as u64)
    }

    fn interval(&self) -> Duration {
        Duration::from_nanos(
            (self.clump as u64)
                .saturating_mul(1_000_000_000)
                .checked_div(self.pps)
                .unwrap_or(0)
                .max(1),
        )
    }
}

/// The process-wide pacer configuration, resolved once: by the first
/// `createServer({ egressPacer })` ([`install_config`]) or, failing that, from
/// the environment on first use. One schedule and one thread per process, so
/// there is exactly one configuration.
static CONFIG: OnceLock<Option<PacerConfig>> = OnceLock::new();

/// The resolved configuration. `None` means the pacer is off and the mirror
/// send runs its inline loop unchanged.
///
/// A malformed or out-of-range environment value warns once and falls back to
/// its default (see [`config_from_env`]). This path must never throw: it runs inside a synchronous N-API method whose whole
/// contract is that it does not.
pub(crate) fn config() -> Option<&'static PacerConfig> {
    CONFIG.get_or_init(config_from_env).as_ref()
}

/// The environment fallback (`WEBTRANSPORT_PACER_PPS`, `_CLUMP`, `_QUEUE_MS`).
///
/// Like every other knob, a malformed or out-of-range value logs one warning
/// (this runs once, behind `CONFIG`) and falls back to its default: off for
/// the rate, 32 for the clump, 250 for the window.
fn config_from_env() -> Option<PacerConfig> {
    let env = |name: &str| std::env::var(name).ok();
    let pps = match parse_knob(
        "WEBTRANSPORT_PACER_PPS",
        env("WEBTRANSPORT_PACER_PPS").as_deref(),
        0,
        PPS_MAX,
    ) {
        Knob::Unset | Knob::Value(0) => return None,
        Knob::Value(v) => v,
        Knob::Invalid(msg) => {
            crate::warn_invalid_knob(&msg, "0, pacer off");
            return None;
        }
    };
    let clump = match parse_knob(
        "WEBTRANSPORT_PACER_CLUMP",
        env("WEBTRANSPORT_PACER_CLUMP").as_deref(),
        1,
        CLUMP_MAX as u64,
    ) {
        Knob::Value(v) => Some(v),
        Knob::Unset => None,
        Knob::Invalid(msg) => {
            crate::warn_invalid_knob(&msg, &CLUMP_DEFAULT.to_string());
            None
        }
    };
    let queue_ms = match parse_knob(
        "WEBTRANSPORT_PACER_QUEUE_MS",
        env("WEBTRANSPORT_PACER_QUEUE_MS").as_deref(),
        1,
        QUEUE_MS_MAX,
    ) {
        Knob::Value(v) => Some(v),
        Knob::Unset => None,
        Knob::Invalid(msg) => {
            crate::warn_invalid_knob(&msg, &QUEUE_MS_DEFAULT.to_string());
            None
        }
    };
    Some(pacer_config(pps, clump, queue_ms))
}

mod config;
mod core;
#[cfg(test)]
use config::reconcile;
pub(crate) use config::{
    check_config, install_config, option_config, pacer_config, parse_knob, Knob,
};
mod metrics;
mod priority;
mod reports;
mod worker;

use core::{pacer, wait_until, Job, PacerCore};
#[cfg(test)]
use metrics::Counters;
#[cfg(test)]
use metrics::{read_mark, take_mark, MARKS_MAX};
pub(crate) use metrics::{snapshot, stats_json};
use metrics::{
    ADMITTED, CLUMPS, DEFERRED_FAILURES, LATE_CLUMPS, LATE_NANOS_MAX, LATE_NANOS_MAX_WINDOW,
    REFUSED, RESETS, SUBMITS, THREAD_STARTS, THREAD_START_FAILURES,
};
use priority::{apply_priority, priority_achieved, priority_json, priority_request};
#[cfg(test)]
use priority::{parse_priority, PriorityRequest};
#[cfg(test)]
use reports::MIRROR_REPORTS_CAP;
pub(crate) use reports::{
    admit_by_bytes, admit_count, admit_per_index, drain_reports, reports_dropped,
};
use reports::{record_report, reports as reports_ring, REPORTS_DROPPED};
pub(crate) use worker::submit;
#[cfg(test)]
use worker::{drain_paced, FAIL_SPAWN_FOR_TESTS};

#[cfg(test)]
#[path = "egress_pacer_tests.rs"]
mod tests;
