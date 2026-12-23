use super::latency_probe::AtomicHistogram;
use super::*;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

/// Client-side half of the latency instrumentation: round-trip time against the
/// client's own clock (no cross-process clock assumption at all), and the
/// client's own send-schedule lag, which is how generator saturation gets
/// separated from server latency instead of being blamed on the server.
#[derive(Default)]
pub(super) struct LatencyProbe {
    pub(super) rtt: AtomicHistogram,
    /// Server echo send instant → this datagram returning from
    /// `receive_datagram`. The egress half of the registered ingest-vs-egress
    /// cross-check, measured on the same datagram as the ingest half and against
    /// the same `CLOCK_MONOTONIC` both processes read.
    pub(super) egress: AtomicHistogram,
    /// This client's send instant → the server's echo send instant: the server's
    /// ingest and turnaround legs added together, computed here from two stamps
    /// in one payload. Its whole job is to be compared against the server's own
    /// two histograms — if the two processes disagree about the same datagrams,
    /// the shared-clock assumption is broken and the cross-check is void.
    pub(super) upstream_plus_turnaround: AtomicHistogram,
    /// Echoes that came back stamped but with no echo instant in them — a
    /// version-1 stamp, or a server that did not stamp. Counted, never inferred:
    /// treating a missing instant as zero would report an egress latency of
    /// "since the machine booted".
    pub(super) echo_missing_echo_instant: AtomicU64,
    /// Wake lateness only: the *first* datagram of each send event against its
    /// deadline. Recording every datagram would fold the burst's own duration
    /// into the tick arm's lag and make it grow with rate for a structural
    /// reason that has nothing to do with saturation.
    pub(super) schedule_lag: AtomicHistogram,
    /// How long a whole send event took to push out, first datagram to last.
    /// Always zero in the uniform arm, where a send event is one datagram.
    pub(super) burst_spread: AtomicHistogram,
    pub(super) echo_unstamped: AtomicU64,
    pub(super) ticks_skipped: AtomicU64,
    pub(super) send_events: AtomicU64,
    /// Longest window any single session actually spent offering load, and the
    /// sum across sessions that offered any. Requested volume is derived from
    /// the measured window, never from the nominal `--duration`: a step that ran
    /// short would otherwise be judged against load it was never given time to
    /// send, and a session that died would be judged against nothing.
    drive_ns_max: AtomicU64,
    drive_ns_total: AtomicU64,
    sessions_driving: AtomicU64,
}

impl LatencyProbe {
    /// One session finished offering load, having done so for `drive_ns`.
    pub(super) fn record_drive(&self, drive_ns: u64) {
        self.drive_ns_max.fetch_max(drive_ns, Ordering::Relaxed);
        self.drive_ns_total.fetch_add(drive_ns, Ordering::Relaxed);
        self.sessions_driving.fetch_add(1, Ordering::Relaxed);
    }

    pub(super) fn to_json(&self, arrival: ArrivalProfile, effective_rate: f64) -> String {
        let driving = self.sessions_driving.load(Ordering::Relaxed);
        let mean_drive_sec = if driving == 0 {
            0.0
        } else {
            self.drive_ns_total.load(Ordering::Relaxed) as f64 / driving as f64 / 1e9
        };
        format!(
            concat!(
                "{{\"arrival\":\"{}\",\"effectiveDatagramsPerSecPerSession\":{:.3},",
                "\"rtt\":{},\"scheduleLag\":{},\"burstSpread\":{},",
                "\"egressOneWay\":{},\"upstreamPlusTurnaround\":{},",
                "\"echoMissingEchoInstant\":{},",
                "\"echoUnstamped\":{},\"ticksSkipped\":{},\"sendEvents\":{},",
                "\"driveWindowSec\":{:.6},\"driveWindowMeanSec\":{:.6},\"sessionsDriving\":{}}}"
            ),
            arrival.as_str(),
            effective_rate,
            self.rtt.to_json(),
            self.schedule_lag.to_json(),
            self.burst_spread.to_json(),
            self.egress.to_json(),
            self.upstream_plus_turnaround.to_json(),
            self.echo_missing_echo_instant.load(Ordering::Relaxed),
            self.echo_unstamped.load(Ordering::Relaxed),
            self.ticks_skipped.load(Ordering::Relaxed),
            self.send_events.load(Ordering::Relaxed),
            self.drive_ns_max.load(Ordering::Relaxed) as f64 / 1e9,
            mean_drive_sec,
            driving,
        )
    }
}

pub(super) fn session_load_pending(
    elapsed: Duration,
    duration: Duration,
    first_datagram_due: Option<Duration>,
) -> bool {
    // A stream tick may win select at the exact end of a one-period workload.
    // Finish the first datagram already due in that window, exactly once.
    elapsed < duration || first_datagram_due.is_some_and(|due| due <= duration)
}

/// Deadline generator shared by both arrival profiles.
///
/// Both profiles are the same machine with different `(period, burst)`: uniform
/// is `(1/rate, 1)`, tick is `(1/tick_hz, rate/tick_hz)`. Keeping one
/// implementation means the two arms cannot drift apart in some detail nobody
/// looked at.
#[derive(Clone, Copy)]
pub(super) struct DatagramSchedule {
    pub(super) anchor: Instant,
    pub(super) anchor_ns: u64,
    pub(super) period_ns: u64,
    pub(super) burst: u64,
    /// Index of the next event. Zero denotes the phase itself if still ahead.
    pub(super) index: u64,
}

impl DatagramSchedule {
    pub(super) fn deadline(&self) -> Instant {
        self.anchor + Duration::from_nanos(self.period_ns.saturating_mul(self.index))
    }

    pub(super) fn intended_ns(&self) -> u64 {
        self.anchor_ns + self.period_ns.saturating_mul(self.index)
    }

    /// Skip past events whose deadline is already in the past, the way
    /// `MissedTickBehavior::Skip` does — a backlogged generator must not run
    /// away and reshape the offered load. The skipped count is reported so the
    /// shortfall shows up as evidence rather than as a mystery.
    pub(super) fn catch_up(&mut self, now: Instant) -> u64 {
        let elapsed = now.saturating_duration_since(self.anchor).as_nanos() as u64;
        let min_index = elapsed / self.period_ns + 1;
        if min_index > self.index {
            let skipped = min_index - self.index;
            self.index = min_index;
            skipped
        } else {
            0
        }
    }
}

impl DatagramSchedule {
    pub(super) fn window_start(&mut self, ready: Instant, direct: bool) -> Instant {
        // For a staggered timer the anchor already includes the session
        // phase. If it is still ahead, that instant is the first in-window
        // event. Adding another period would silently omit one datagram.
        // Tick grids have a common past anchor. Direct clocks retain their
        // separate one-period lead and phase-aligned window.
        if !direct && ready < self.anchor {
            self.index = 0;
        } else {
            self.catch_up(ready);
        }
        // Use the next assigned phase so the last release gets a full period.
        if direct { self.deadline() } else { ready }
    }
}

pub(super) fn arrival_grid(
    arrival: ArrivalProfile,
    datagrams_per_sec: u64,
    tick_hz: u64,
    latency_stamp: bool,
    group: u64,
) -> (u64, u64) {
    if datagrams_per_sec == 0 {
        return (1_000_000_000, 0);
    }
    if group > 1 {
        return (group * 1_000_000_000 / datagrams_per_sec, group);
    }
    match arrival {
        // A per-datagram timer cannot outrun the OS timer wheel: asking tokio
        // for a 0.9 ms period on a ~1 ms granularity clock silently halves the
        // offered rate. So the uniform arm keeps its period at or above
        // MIN_UNIFORM_PERIOD_NS and sends the smallest whole burst that still
        // hits the requested rate exactly. Below ~500/s/session that is one
        // datagram per wake, exactly as before; above it the arm becomes
        // mildly bursty (at most a handful of datagrams), which is disclosed
        // rather than hidden — and sessions stay phase-staggered, so aggregate
        // arrivals remain spread.
        ArrivalProfile::Uniform => {
            // The floor applies to latency runs only. Every other caller keeps
            // the historical one-datagram-per-wake shape, because changing the
            // arrival process of an existing gate would silently invalidate
            // comparisons against every stamp already taken with it.
            let min_period_ns = if latency_stamp {
                MIN_UNIFORM_PERIOD_NS
            } else {
                1
            };
            let burst = (datagrams_per_sec * min_period_ns)
                .div_ceil(1_000_000_000)
                .max(1);
            ((burst * 1_000_000_000 / datagrams_per_sec).max(1), burst)
        }
        ArrivalProfile::Tick => (
            (1_000_000_000 / tick_hz.max(1)).max(1),
            (datagrams_per_sec as f64 / tick_hz.max(1) as f64)
                .round()
                .max(1.0) as u64,
        ),
    }
}

/// A select started before cutoff may wake after it. Only a first probe
/// already due in this window may finish late (including a one-period run).
pub(super) fn timer_send_allowed(due: Instant, end: Instant, now: Instant, first: bool) -> bool {
    (first && due <= end) || (due < end && now < end)
}

// Reader tokens count successful submissions. A truncated timer period must
// never create an extra token just before the exclusive time cutoff.
pub(super) fn reader_slot_available(
    sent: u64,
    rate: u64,
    duration: Duration,
    elapsed: Duration,
) -> bool {
    elapsed < duration && sent < rate.saturating_mul(duration.as_secs())
}
