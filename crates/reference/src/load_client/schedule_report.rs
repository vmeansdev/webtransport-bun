use super::DatagramSchedule;
use std::time::{Duration, Instant};

pub(super) struct Report {
    pub(super) index: usize,
    pub(super) reason: EndReason,
    pub(super) finished: bool,
    pub(super) cleanup_complete: bool,
    pub(super) drive_elapsed_ns: u128,
    pub(super) duplicate_finish: bool,
    pub(super) duration_ns: u128,
    pub(super) dg_period_ns: u64,
    pub(super) dg_first_offset_ns: u128,
    pub(super) stream_period_ns: u128,
    pub(super) stream_phase_ns: u128,
    pub(super) initial_skipped_before_window: u64,
    pub(super) dg_first_index: u64,
    pub(super) dg_end_index: u64,
    pub(super) dg_terminal_index: u64,
    pub(super) dg_nominal: u64,
    pub(super) dg_ticks: u64,
    pub(super) dg_late: u64,
    pub(super) dg_after_end: u64,
    pub(super) dg_attempts: u64,
    pub(super) dg_accepted: u64,
    pub(super) dg_failed: u64,
    pub(super) dg_skipped: u64,
    pub(super) stream_nominal: u64,
    pub(super) stream_next_index: u64,
    pub(super) stream_skipped: u64,
    pub(super) stream_consumed: u64,
    pub(super) stream_late: u64,
    pub(super) stream_discarded_at_deadline: u64,
    pub(super) stream_outside_window: u64,
    pub(super) stream_attempts: u64,
    pub(super) stream_opened: u64,
    pub(super) stream_written: u64,
    pub(super) intended_uni: u64,
    pub(super) intended_bidi: u64,
    pub(super) actual_uni: u64,
    pub(super) actual_bidi: u64,
    pub(super) stream_completed: u64,
    pub(super) stream_failed_open: u64,
    pub(super) stream_failed_write: u64,
    pub(super) stream_failed_fin: u64,
    pub(super) stream_cancelled: u64,
    pub(super) stage: StreamStage,
}
fn exclusive_index(anchor: Instant, period_ns: u64, end: Instant) -> u64 {
    end.saturating_duration_since(anchor)
        .as_nanos()
        .div_ceil(period_ns as u128)
        .min(u64::MAX as u128) as u64
}
impl Report {
    #[expect(
        clippy::too_many_arguments,
        reason = "mirrors the DatagramSchedule fields and per-session counts the report records"
    )]
    pub(super) fn new(
        index: usize,
        schedule: DatagramSchedule,
        start: Instant,
        duration: Duration,
        dg: u64,
        streams: u64,
        stream_phase: Duration,
        initial: u64,
    ) -> Self {
        Self {
            index,
            reason: EndReason::Cancelled,
            finished: false,
            cleanup_complete: false,
            drive_elapsed_ns: 0,
            duplicate_finish: false,
            duration_ns: duration.as_nanos(),
            dg_period_ns: schedule.period_ns,
            dg_first_offset_ns: schedule
                .deadline()
                .saturating_duration_since(start)
                .as_nanos(),
            stream_period_ns: if streams > 0 {
                1_000_000_000 / streams as u128
            } else {
                0
            },
            stream_phase_ns: stream_phase.as_nanos(),
            initial_skipped_before_window: initial,
            dg_first_index: schedule.index,
            dg_end_index: exclusive_index(schedule.anchor, schedule.period_ns, start + duration),
            dg_terminal_index: schedule.index,
            dg_nominal: dg * duration.as_secs(),
            dg_ticks: 0,
            dg_late: 0,
            dg_after_end: 0,
            dg_attempts: 0,
            dg_accepted: 0,
            dg_failed: 0,
            dg_skipped: 0,
            stream_nominal: streams * duration.as_secs(),
            stream_next_index: 0,
            stream_skipped: 0,
            stream_consumed: 0,
            stream_late: 0,
            stream_discarded_at_deadline: 0,
            stream_outside_window: 0,
            stream_attempts: 0,
            stream_opened: 0,
            stream_written: 0,
            intended_uni: 0,
            intended_bidi: 0,
            actual_uni: 0,
            actual_bidi: 0,
            stream_completed: 0,
            stream_failed_open: 0,
            stream_failed_write: 0,
            stream_failed_fin: 0,
            stream_cancelled: 0,
            stage: StreamStage::None,
        }
    }
    pub(super) fn consistent(&self) -> bool {
        let window_slots = self.dg_end_index.saturating_sub(self.dg_first_index);
        let terminal = self.dg_terminal_index.min(self.dg_end_index);
        let traversed = terminal.saturating_sub(self.dg_first_index);
        self.finished
            && self.cleanup_complete
            && self.reason == EndReason::WindowElapsed
            && self.drive_elapsed_ns >= self.duration_ns
            && !self.duplicate_finish
            && self.dg_end_index >= self.dg_first_index
            && self.dg_ticks == self.dg_attempts
            && self.dg_attempts == self.dg_accepted + self.dg_failed
            && self.dg_attempts + self.dg_skipped == traversed
            && traversed <= window_slots
            && self.stream_consumed == self.stream_attempts + self.stream_discarded_at_deadline
            && self.stream_next_index == self.stream_consumed + self.stream_skipped
            && self.stream_next_index <= self.stream_nominal
            && self.intended_uni + self.intended_bidi == self.stream_consumed
            && self.actual_uni + self.actual_bidi == self.stream_attempts
            && self.stream_attempts
                == self.stream_completed
                    + self.stream_failed_open
                    + self.stream_failed_write
                    + self.stream_failed_fin
                    + self.stream_cancelled
            && self.stream_completed <= self.stream_written
            && self.stream_written <= self.stream_opened
            && self.stream_opened <= self.stream_attempts
            && self.stage == StreamStage::None
    }
    pub(super) fn json(&self) -> String {
        let slots = self.dg_end_index.saturating_sub(self.dg_first_index);
        let remaining = self.dg_end_index.saturating_sub(self.dg_terminal_index);
        let stream_remaining = self.stream_nominal.saturating_sub(self.stream_next_index);
        format!(
            concat!(
                "{{\"index\":{},\"scheduler\":\"uniform-timer\",\"reason\":\"{}\",\"finished\":{},\"cleanupComplete\":{},\"driveElapsedNs\":{},\"duplicateFinish\":{},",
                "\"durationNs\":{},\"datagramPeriodNs\":{},\"datagramFirstOffsetNs\":{},",
                "\"streamPeriodNs\":{},\"streamPhaseNs\":{},",
                "\"datagrams\":{{\"nominal\":{},\"windowSlots\":{},\"initialSkippedBeforeWindow\":{},",
                "\"firstIndex\":{},\"endIndex\":{},\"terminalIndex\":{},\"ticks\":{},\"lateTicks\":{},",
                "\"afterWindowTicks\":{},\"attempted\":{},\"accepted\":{},\"failed\":{},\"skipped\":{},\"remainingAtEnd\":{}}},",
                "\"streams\":{{\"nominal\":{},\"consumed\":{},\"lateTicks\":{},\"discardedAtDeadline\":{},\"outsideWindowTicks\":{},\"nextIndex\":{},\"skipped\":{},",
                "\"remainingAtEnd\":{},\"attempted\":{},\"opened\":{},\"written\":{},\"completed\":{},",
                "\"failedOpen\":{},\"failedWrite\":{},\"failedFin\":{},\"cancelled\":{},",
                "\"intendedUni\":{},\"intendedBidi\":{},\"actualUni\":{},\"actualBidi\":{}}}}}"
            ),
            self.index,
            self.reason.name(),
            self.finished,
            self.cleanup_complete,
            self.drive_elapsed_ns,
            self.duplicate_finish,
            self.duration_ns,
            self.dg_period_ns,
            self.dg_first_offset_ns,
            self.stream_period_ns,
            self.stream_phase_ns,
            self.dg_nominal,
            slots,
            self.initial_skipped_before_window,
            self.dg_first_index,
            self.dg_end_index,
            self.dg_terminal_index,
            self.dg_ticks,
            self.dg_late,
            self.dg_after_end,
            self.dg_attempts,
            self.dg_accepted,
            self.dg_failed,
            self.dg_skipped,
            remaining,
            self.stream_nominal,
            self.stream_consumed,
            self.stream_late,
            self.stream_discarded_at_deadline,
            self.stream_outside_window,
            self.stream_next_index,
            self.stream_skipped,
            stream_remaining,
            self.stream_attempts,
            self.stream_opened,
            self.stream_written,
            self.stream_completed,
            self.stream_failed_open,
            self.stream_failed_write,
            self.stream_failed_fin,
            self.stream_cancelled,
            self.intended_uni,
            self.intended_bidi,
            self.actual_uni,
            self.actual_bidi
        )
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum EndReason {
    Cancelled,
    WindowElapsed,
    PeerClosed,
    ReceiveFailed,
    Refused,
    TimerStopped,
    ClockUnavailable,
}
impl EndReason {
    pub(super) fn name(self) -> &'static str {
        match self {
            Self::Cancelled => "cancelled",
            Self::WindowElapsed => "window-elapsed",
            Self::PeerClosed => "peer-closed",
            Self::ReceiveFailed => "receive-failed",
            Self::Refused => "refused",
            Self::TimerStopped => "timer-stopped",
            Self::ClockUnavailable => "clock-unavailable",
        }
    }
}
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum StreamStage {
    None,
    Opening,
    Writing,
    Finishing,
}
