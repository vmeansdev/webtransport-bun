use super::*;
use crate::g6_protocol::{first_tick_offset, ticks_due_after};
use std::time::Duration;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum SendWindowKind {
    Steady,
    Storm,
    Post,
}

#[derive(Debug)]
pub(super) struct ActiveSendWindow {
    pub(super) kind: SendWindowKind,
    /// The driver's flip instant for this phase, shared by every session, so
    /// the window's schedule is the registered one rather than one that
    /// starts whenever this session happened to wake.
    pub(super) started_at: tokio::time::Instant,
    pub(super) ticker: tokio::time::Interval,
    /// Ticks this session has fired or skipped inside this window — its own
    /// local ledger, matched against the window's due count at close so the
    /// never-presented boundary remainder is measured, not inferred.
    pub(super) processed: u64,
    /// The registered schedule's total demand for this window: ticks due over
    /// the registered phase duration. Sends stop here — the registered window
    /// is the offer, and a late-observed drain flip must not stretch it.
    pub(super) capacity: Option<u64>,
}

/* -------------------------------------------------------------------------- */
/* Pure helpers — everything a unit test can reach without a network           */
/* -------------------------------------------------------------------------- */

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[cfg(test)]
pub(super) struct ScheduleAccounting {
    pub(super) due: u64,
    pub(super) fired: u64,
    pub(super) skipped: u64,
    pub(super) unpresented: u64,
}

#[cfg(test)]
impl ScheduleAccounting {
    pub(super) fn reconciled(self) -> bool {
        self.due
            == self
                .fired
                .saturating_add(self.skipped)
                .saturating_add(self.unpresented)
    }
}

#[cfg(test)]
pub(super) fn schedule_accounting(
    elapsed: Duration,
    interval: Duration,
    phase_offset: f64,
    fired: u64,
    skipped: u64,
    processed: u64,
    capacity: Option<u64>,
) -> ScheduleAccounting {
    let wall_due = ticks_due_after(elapsed, interval, phase_offset);
    let due = capacity.map_or(wall_due, |cap| wall_due.min(cap));
    ScheduleAccounting {
        due,
        fired,
        skipped,
        unpresented: due.saturating_sub(processed),
    }
}

pub(super) fn send_window_kind(phase: u8) -> Option<SendWindowKind> {
    match phase {
        PHASE_STEADY => Some(SendWindowKind::Steady),
        PHASE_STORM => Some(SendWindowKind::Storm),
        PHASE_POST => Some(SendWindowKind::Post),
        _ => None,
    }
}

pub(super) fn phase_records_steady_drain(phase: u8) -> bool {
    matches!(phase, PHASE_STEADY | PHASE_DRAIN)
}

pub(super) fn phase_records_storm_survivors(phase: u8, severed: bool) -> bool {
    !severed && phase == PHASE_STORM
}

/// Whether session `index` is in the severed cohort. The cohort is the *first*
/// `cohort` indices and nothing about a session's behaviour depends on its
/// index otherwise, so "severed" and "survivor" are decided before the run and
/// cannot be chosen after it.
pub(super) fn is_severed(index: usize, cohort: usize) -> bool {
    index < cohort
}

/* -------------------------------------------------------------------------- */
/* Session task                                                                */
/* -------------------------------------------------------------------------- */

/// The registered duration of a send window: what the workload contract says
/// this phase offers, and therefore the cap on its due count. A drain flip the
/// session observes late must not stretch the offer, and a session that died
/// early is charged only for the ticks its schedule actually reached.
fn registered_window_duration(kind: SendWindowKind, options: &Options) -> Duration {
    match kind {
        SendWindowKind::Steady => options.steady,
        SendWindowKind::Storm => options.storm_window,
        SendWindowKind::Post => options.post_storm,
    }
}

/// Book this session's share of the offered denominator, once, at the instant
/// it stops sending. The due count is the registered schedule's demand — the
/// wall-clock due capped at the window's registered capacity — and the ticks
/// that demand covers but the ticker never presented before close are booked
/// to the separate unpresented counter, measured here against the session's
/// own processed ledger rather than inferred later from the global counters.
#[allow(clippy::too_many_arguments)]
fn account_window_ticks(
    shared: &Shared,
    shard: Option<&ShardStats>,
    track_schedule: bool,
    kind: SendWindowKind,
    started_at: tokio::time::Instant,
    interval: Duration,
    phase_offset: f64,
    severed: bool,
    processed: u64,
    capacity: Option<u64>,
) {
    if !track_schedule {
        return;
    }
    let wall_due = ticks_due_after(started_at.elapsed(), interval, phase_offset);
    let due = capacity.map_or(wall_due, |cap| wall_due.min(cap));
    let unpresented = due.saturating_sub(processed);
    shared.lifetime.record_due(due);
    shared.lifetime.record_unpresented(unpresented);
    match kind {
        SendWindowKind::Steady => {
            shared.steady.record_due(due);
            shared.steady.record_unpresented(unpresented);
            if let Some(shard) = shard {
                shard.steady.record_due(due);
                shard.steady.record_unpresented(unpresented);
            }
        }
        SendWindowKind::Storm if !severed => {
            shared.storm_survivors.record_due(due);
            shared.storm_survivors.record_unpresented(unpresented);
            if let Some(shard) = shard {
                shard.storm_survivors.record_due(due);
                shard.storm_survivors.record_unpresented(unpresented);
            }
        }
        SendWindowKind::Post | SendWindowKind::Storm => {}
    }
}

#[cfg(test)]
pub(super) fn window_schedule_accounting(
    elapsed: Duration,
    interval: Duration,
    phase_offset: f64,
    fired: u64,
    skipped: u64,
    processed: u64,
    capacity: Option<u64>,
) -> ScheduleAccounting {
    schedule_accounting(
        elapsed,
        interval,
        phase_offset,
        fired,
        skipped,
        processed,
        capacity,
    )
}

fn open_send_window(
    kind: SendWindowKind,
    options: &Options,
    phase_offset: f64,
    opened_at: tokio::time::Instant,
) -> ActiveSendWindow {
    let interval = options.send_interval;
    // The window starts at the driver's flip instant, shared by every
    // session. A session that wakes late gets its missed ticks presented
    // immediately by the Skip ticker — honest lag and skips — instead of a
    // silently shorter window.
    let started_at = opened_at;
    let offset = first_tick_offset(interval, phase_offset);
    let mut ticker = tokio::time::interval_at(started_at + offset, interval);
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let capacity = Some(ticks_due_after(
        registered_window_duration(kind, options),
        interval,
        phase_offset,
    ));
    ActiveSendWindow {
        kind,
        started_at,
        ticker,
        processed: 0,
        capacity,
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn sync_send_window(
    shared: &Shared,
    shard: Option<&ShardStats>,
    track_schedule: bool,
    active: &mut Option<ActiveSendWindow>,
    desired: Option<SendWindowKind>,
    options: &Options,
    phase_offset: f64,
    severed: bool,
    opened_at: tokio::time::Instant,
) {
    if active.as_ref().map(|window| window.kind) == desired {
        return;
    }
    if let Some(window) = active.take() {
        account_window_ticks(
            shared,
            shard,
            track_schedule,
            window.kind,
            window.started_at,
            options.send_interval,
            phase_offset,
            severed,
            window.processed,
            window.capacity,
        );
    }
    if let Some(kind) = desired {
        *active = Some(open_send_window(kind, options, phase_offset, opened_at));
    }
}
