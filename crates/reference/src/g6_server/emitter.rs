// Frozen instrument (exception, proposal-p4 4.53): the per-tick phase-file
// read and its text match, the two connection-list clones, the live-player
// list collected per slice, the per-tick snapshot aggregate and the fresh
// snapshot datagram buffer are part of the measured relay. Spec 3.17 keeps measurement cadence and load generation as
// they are, and changing them would move server CPU and phase-boundary timing
// in sealed comparisons; the WebSocket comparator carries its own costs.
// Expires with the next g6 instrument revision (a new campaign baseline),
// which should read the phase off-worker as a parsed enum, aggregate the
// snapshot once, and send `Bytes`.
use super::*;
use crate::g6_protocol::{G6ServerCorePlan, encode_snapshot_datagram, observe_tick};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use tokio::time::MissedTickBehavior;

fn planned_sessions_in_slice(
    planned_sessions: usize,
    slices_per_tick: usize,
    slice_index: usize,
) -> usize {
    let safe_slices = usize::max(1, slices_per_tick);
    let per_slice = planned_sessions.div_ceil(safe_slices);
    let slot = slice_index % safe_slices;
    let from = slot * per_slice;
    let to = usize::min(from + per_slice, planned_sessions);
    to.saturating_sub(from)
}

fn planned_snapshot_due_for_slice(
    planned_sessions: usize,
    plan: &G6ServerCorePlan,
    slice_index: usize,
) -> u64 {
    (planned_sessions_in_slice(planned_sessions, plan.slices_per_tick, slice_index)
        * plan.snapshot_datagrams) as u64
}

pub(super) fn book_snapshot_due_until(
    counters: &mut ServerCounters,
    planned_sessions: usize,
    plan: &G6ServerCorePlan,
    booked_slices: &mut usize,
    target_slices: usize,
) {
    while *booked_slices < target_slices {
        counters.emitter.snapshot_due +=
            planned_snapshot_due_for_slice(planned_sessions, plan, *booked_slices);
        *booked_slices += 1;
    }
}

fn active_players(connections: &[SessionHandle]) -> Vec<SessionHandle> {
    connections
        .iter()
        .filter(|handle| handle.alive.load(Ordering::Relaxed))
        .filter(|handle| {
            handle
                .kind
                .lock()
                .map(|kind| *kind == SessionKind::Player)
                .unwrap_or(false)
        })
        .cloned()
        .collect()
}

pub(super) async fn emitter_loop(
    shared: Arc<SharedState>,
    phase_path: Option<PathBuf>,
    options: Options,
    stop: Arc<AtomicBool>,
) {
    let plan = G6ServerCorePlan::registered();
    let interval = Duration::from_millis(plan.slice_ms);
    let mut ticker = tokio::time::interval(interval);
    ticker.set_missed_tick_behavior(MissedTickBehavior::Skip);
    let mut sequence = 0u64;
    let mut steady_anchor = None;
    let mut booked_slices = 0usize;
    let mut emitted_slices = 0usize;
    let total_steady_slices = (options.duration_secs * plan.emitter_slice_hz) as usize;
    loop {
        let _scheduled = ticker.tick().await;
        let observed = tokio::time::Instant::now();
        let phase = phase_from_file(phase_path.as_ref());
        {
            let connections = shared
                .connections
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .clone();
            let mut measurements = shared
                .measurements
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if phase == "steady" {
                let snapshot = capture_measurement_snapshot(&connections);
                if measurements.steady_start.is_none() {
                    measurements.steady_start = Some(snapshot);
                }
                if let Some(rss) = snapshot.rss_mb {
                    measurements.rss_max_mb = Some(
                        measurements
                            .rss_max_mb
                            .map(|current| current.max(rss))
                            .unwrap_or(rss),
                    );
                }
            } else if measurements.steady_start.is_some()
                && measurements.drain_start.is_none()
                && phase != "connect"
            {
                let snapshot = capture_measurement_snapshot(&connections);
                measurements.drain_start = Some(snapshot);
                measurements.synchronized = phase == "drain";
                if let Some(rss) = snapshot.rss_mb {
                    measurements.rss_max_mb = Some(
                        measurements
                            .rss_max_mb
                            .map(|current| current.max(rss))
                            .unwrap_or(rss),
                    );
                }
            }
        }
        // Without a phase file the phase is always "steady"; the flag is
        // then the only way out. Checked after this tick's measurement, as
        // the "stop" phase is.
        if phase == "stop" || stop.load(Ordering::Relaxed) {
            break;
        }
        if phase != "steady" {
            if steady_anchor.is_some() {
                let mut counters = shared
                    .counters
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                book_snapshot_due_until(
                    &mut counters,
                    options.sessions,
                    &plan,
                    &mut booked_slices,
                    total_steady_slices,
                );
            }
            steady_anchor = None;
            booked_slices = 0;
            emitted_slices = 0;
            continue;
        }
        let anchor = steady_anchor.get_or_insert(observed);
        let actual_ns = latency_probe::monotonic_ns();
        let elapsed = observed.saturating_duration_since(*anchor);
        let due_slices = usize::min(
            total_steady_slices,
            (elapsed.as_nanos() / interval.as_nanos()) as usize + 1,
        );
        {
            let mut counters = shared
                .counters
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            book_snapshot_due_until(
                &mut counters,
                options.sessions,
                &plan,
                &mut booked_slices,
                due_slices,
            );
        }
        if emitted_slices >= total_steady_slices {
            continue;
        }
        let observation = observe_tick(
            *anchor + interval * (emitted_slices as u32),
            observed,
            actual_ns,
            interval,
        );
        let intended_ns = observation.intended_ns;
        let connections = shared
            .connections
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone();
        let players = active_players(&connections);
        if players.is_empty() {
            emitted_slices += 1;
            continue;
        }
        let per_slice = players.len().div_ceil(plan.slices_per_tick);
        let slot = emitted_slices % plan.slices_per_tick;
        let from = slot * per_slice;
        let to = usize::min(from + per_slice, players.len());
        for handle in players.iter().skip(from).take(to.saturating_sub(from)) {
            let mut batch_sent = 0u64;
            for _ in 0..plan.snapshot_datagrams {
                sequence += 1;
                let datagram = encode_snapshot_datagram(intended_ns, actual_ns, sequence);
                if handle.connection.send_datagram(datagram).is_ok() {
                    batch_sent += 1;
                }
            }
            let mut counters = shared
                .counters
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            counters.emitter.snapshot_issued += batch_sent;
            if batch_sent < plan.snapshot_datagrams as u64 {
                counters.emitter.send_errors += 1;
            }
        }
        emitted_slices += 1;
    }
}
