//! Optional accounting for the uniform timer workload. Other schedulers need separate evidence.
use super::{ArrivalProfile, ClientMode, Counters, DatagramSchedule};
use std::io::Write;
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

pub(super) struct Diagnostics {
    path: PathBuf,
    reports: Mutex<Vec<Report>>,
}
impl Diagnostics {
    pub(super) fn from_env() -> Option<Self> {
        std::env::var_os("LOAD_SCHEDULE_DIAGNOSTICS").map(|path| Self {
            path: path.into(),
            reports: Mutex::new(Vec::new()),
        })
    }
    /// `record` runs in `SessionDiagnostic::drop`, so a panic here during
    /// unwinding would abort. A push leaves the Vec consistent, and `write`
    /// rejects a missing or duplicate report, so recovering hides nothing.
    fn reports(&self) -> MutexGuard<'_, Vec<Report>> {
        self.reports.lock().unwrap_or_else(PoisonError::into_inner)
    }
    fn record(&self, report: Report) {
        self.reports().push(report);
    }
    pub(super) fn write(
        &self,
        expected: usize,
        counters: &Counters,
    ) -> Result<(), Box<dyn std::error::Error>> {
        let mut reports = self.reports();
        reports.sort_by_key(|r| r.index);
        if reports.len() != expected || reports.iter().enumerate().any(|(i, r)| i != r.index) {
            return Err("missing or duplicate schedule diagnostics".into());
        }
        let valid =
            reports.iter().all(Report::consistent) && Self::matches_counters(&reports, counters);
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&self.path)?;
        for r in reports.iter() {
            writeln!(file, "{}", r.json())?;
        }
        file.flush()?;
        if !valid || reports.iter().any(|r| r.reason != EndReason::WindowElapsed) {
            return Err("inconsistent or incomplete schedule diagnostics".into());
        }
        Ok(())
    }
    fn matches_counters(reports: &[Report], c: &Counters) -> bool {
        let sum = |field: fn(&Report) -> u64| reports.iter().map(field).sum::<u64>();
        sum(|r| r.dg_accepted) == c.datagrams_sent.load(Ordering::Acquire)
            && sum(|r| r.dg_failed) == c.datagrams_err.load(Ordering::Acquire)
            && sum(|r| r.stream_opened) == c.streams_opened.load(Ordering::Acquire)
            && sum(|r| r.stream_opened) == c.load_streams_opened.load(Ordering::Acquire)
            && sum(|r| r.stream_failed_open + r.stream_failed_write + r.stream_failed_fin)
                == c.streams_err.load(Ordering::Acquire)
    }
}
/// The diagnostic accounts only for the uniform timer workload: refuse any
/// other run before it starts. `reader` is set when LOAD_READER_TOKEN is.
pub(super) fn validate(
    options: &super::RunOptions<'_>,
    reader: bool,
) -> Result<(), Box<dyn std::error::Error>> {
    let &super::RunOptions {
        mode,
        arrival,
        latency_stamp: stamp,
        payload_bytes: payload,
        datagrams_per_sec: dg,
        streams_per_sec: streams,
        duration,
        ramp,
        skip_probes,
        ..
    } = options;
    if mode != ClientMode::Load
        || arrival != ArrivalProfile::Uniform
        || stamp
        || payload != 0
        || dg == 0
        || dg >= 200
        || streams == 0
        || 1_000_000_000 % dg != 0
        || 1_000_000_000 % streams != 0
        || duration.subsec_nanos() != 0
        || dg.checked_mul(duration.as_secs()).is_none()
        || streams.checked_mul(duration.as_secs()).is_none()
        || !ramp.is_zero()
        || !skip_probes
        || reader
    {
        return Err("schedule diagnostics require uniform timer, whole seconds, no probes, reader, ramp or payload".into());
    }
    Ok(())
}
#[path = "schedule_report.rs"]
mod report;
pub(super) use report::EndReason;
use report::{Report, StreamStage};
#[path = "schedule_diagnostics_tests.rs"]
#[cfg(test)]
mod tests;
#[cfg(test)]
pub(super) use tests::{GatePoint, TestStreamGate, test_gate};

// The guard records cancellation even when the session future is dropped during an await.
pub(super) struct SessionDiagnostic<'a> {
    store: Option<&'a Diagnostics>,
    report: Option<Report>,
}
impl<'a> SessionDiagnostic<'a> {
    #[expect(
        clippy::too_many_arguments,
        reason = "mirrors the CLI workload options the diagnostic applies to"
    )]
    pub(super) fn new(
        store: Option<&'a Diagnostics>,
        index: usize,
        schedule: DatagramSchedule,
        start: Instant,
        duration: Duration,
        dg: u64,
        streams: u64,
        phase: Duration,
        initial: u64,
    ) -> Self {
        Self {
            store,
            report: store.map(|_| {
                Report::new(
                    index, schedule, start, duration, dg, streams, phase, initial,
                )
            }),
        }
    }
    pub(super) fn datagram_tick(&mut self, schedule: DatagramSchedule, end: Instant, now: Instant) {
        if let Some(r) = &mut self.report {
            r.dg_ticks += 1;
            let due = schedule.deadline();
            if now.saturating_duration_since(due) >= Duration::from_nanos(schedule.period_ns) {
                r.dg_late += 1;
            }
            if now >= end {
                r.dg_after_end += 1;
            }
        }
    }
    pub(super) fn datagram_result(&mut self, accepted: bool) {
        if let Some(r) = &mut self.report {
            r.dg_attempts += 1;
            if accepted {
                r.dg_accepted += 1;
            } else {
                r.dg_failed += 1;
            }
        }
    }
    pub(super) fn datagram_cursor(&mut self, schedule: DatagramSchedule, previous: u64) {
        if let Some(r) = &mut self.report {
            r.dg_skipped += schedule
                .index
                .min(r.dg_end_index)
                .saturating_sub(previous.min(r.dg_end_index));
            r.dg_terminal_index = schedule.index;
        }
    }
    pub(super) fn stream_begin(
        &mut self,
        due: Instant,
        first: Instant,
        period: Duration,
        now: Instant,
        actual_uni: bool,
    ) {
        self.stream_tick(due, first, period, now, Some(actual_uni), None);
    }
    pub(super) fn stream_deadline(
        &mut self,
        due: Instant,
        first: Instant,
        period: Duration,
        now: Instant,
        end: Instant,
    ) {
        self.stream_tick(due, first, period, now, None, Some(end));
    }
    fn stream_tick(
        &mut self,
        due: Instant,
        first: Instant,
        period: Duration,
        now: Instant,
        actual_uni: Option<bool>,
        deadline: Option<Instant>,
    ) {
        if let Some(r) = &mut self.report {
            if deadline.is_some_and(|end| due >= end) {
                r.stream_outside_window += 1;
                return;
            }
            let index =
                (due.saturating_duration_since(first).as_nanos() / period.as_nanos()) as u64;
            r.stream_skipped += index.saturating_sub(r.stream_next_index);
            r.stream_next_index = index.saturating_add(1);
            r.stream_consumed += 1;
            if now.saturating_duration_since(due) >= period {
                r.stream_late += 1;
            }
            if index.is_multiple_of(2) {
                r.intended_uni += 1;
            } else {
                r.intended_bidi += 1;
            }
            if let Some(actual_uni) = actual_uni {
                if actual_uni {
                    r.actual_uni += 1;
                } else {
                    r.actual_bidi += 1;
                }
                r.stream_attempts += 1;
                r.stage = StreamStage::Opening;
            } else {
                r.stream_discarded_at_deadline += 1;
            }
        }
    }
    pub(super) fn stream_opened(&mut self) {
        if let Some(r) = &mut self.report {
            r.stream_opened += 1;
            r.stage = StreamStage::Writing;
        }
    }
    pub(super) fn stream_written(&mut self) {
        if let Some(r) = &mut self.report {
            r.stream_written += 1;
            r.stage = StreamStage::Finishing;
        }
    }
    pub(super) fn stream_result(&mut self, success: bool) {
        if let Some(r) = &mut self.report {
            if success {
                r.stream_completed += 1;
            } else {
                match r.stage {
                    StreamStage::Opening => r.stream_failed_open += 1,
                    StreamStage::Writing => r.stream_failed_write += 1,
                    StreamStage::Finishing => r.stream_failed_fin += 1,
                    StreamStage::None => {}
                }
            }
            r.stage = StreamStage::None;
        }
    }
    pub(super) fn finish(
        &mut self,
        reason: EndReason,
        schedule: DatagramSchedule,
        elapsed: Duration,
    ) {
        if let Some(r) = &mut self.report {
            if r.finished {
                r.duplicate_finish = true;
            } else {
                r.reason = reason;
                r.drive_elapsed_ns = elapsed.as_nanos();
                r.finished = true;
                r.dg_terminal_index = schedule.index;
            }
        }
    }
    pub(super) fn cleanup_complete(&mut self) {
        if let Some(r) = &mut self.report {
            r.cleanup_complete = true;
        }
    }
}
impl Drop for SessionDiagnostic<'_> {
    fn drop(&mut self) {
        if let (Some(store), Some(mut r)) = (self.store, self.report.take()) {
            if r.stage != StreamStage::None {
                r.stream_cancelled += 1;
                r.stage = StreamStage::None;
            }
            store.record(r);
        }
    }
}
