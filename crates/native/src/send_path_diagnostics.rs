//! Fixed-storage diagnostic primitives. These are not transport budgets.

use serde::Serialize;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Instant;

const PHASE_COUNT: usize = 5; // unarmed, connect, steady, drain, idle
const BUCKET_COUNT: usize = 32; // 31 finite bounds, then overflow
const GAUGE_BITS: u32 = 30;
const GAUGE_MASK: u64 = (1 << GAUGE_BITS) - 1;
const EXCLUSIVE: u64 = 1 << 63;
const CLOSED: u64 = 1 << 62;
// Control cuts hold the gate only for fixed-size updates and cut metadata,
// never JSON, I/O or waiting for another component. A scheduling stall invalidates diagnostics rather than
// imposing an unbounded wait on transport work.
const MAX_MUTATION_SPINS: usize = 10_000;

const PHASE_NAMES: [&str; PHASE_COUNT] = ["unarmed", "connect", "steady", "drain", "idle"];
const INTERVAL_NAMES: [&str; 5] = [
    "reflectQueueWait",
    "reflectSendCall",
    "ringFull",
    "flusherEagain",
    "udpQueueWait",
];
const GAUGE_NAMES: [&str; 4] = [
    "reflectReservedSlots",
    "udpPendingPackets",
    "udpPendingBytes",
    "waiterRegistrations",
];
const MAX_COMPONENTS: usize = 64;

#[derive(Clone, Copy)]
pub(crate) enum IntervalKind {
    ReflectQueueWait,
    ReflectSendCall,
    RingFull,
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    FlusherEagain,
    UdpQueueWait,
}
#[derive(Clone, Copy)]
pub(crate) enum GaugeKind {
    ReflectReservedSlots,
    UdpPendingPackets,
    UdpPendingBytes,
    WaiterRegistrations,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct PhaseCut {
    phase: &'static str,
    begin_ns: String,
    end_ns: String,
}
#[derive(Serialize)]
struct NamedHistogram {
    name: &'static str,
    histogram: HistogramSnapshot,
}
#[derive(Serialize)]
struct NamedGauge {
    name: &'static str,
    gauge: GaugeSnapshot,
}
#[derive(Serialize)]
struct PhaseSnapshot {
    phase: &'static str,
    intervals: Vec<NamedHistogram>,
}
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ComponentSnapshot {
    kind: &'static str,
    phase: &'static str,
    created_ns: String,
    created_phase: &'static str,
    errors: u64,
    cuts: Vec<PhaseCut>,
    phases: Vec<PhaseSnapshot>,
    gauges: Vec<NamedGauge>,
}

/// Owned operation timing. An unfinished drop is censored, never a zero sample.
pub(crate) struct Interval {
    owner: Arc<Component>,
    phase: usize,
    kind: IntervalKind,
    started_ns: u64,
    finished: bool,
}
impl Interval {
    fn finish_at(mut self, end_ns: u64) {
        let mutation = self.owner.mutation();
        if let Some(ns) = end_ns.checked_sub(self.started_ns) {
            self.owner.intervals[self.phase][self.kind as usize].completed(
                ns,
                self.owner.phase.load(Ordering::Acquire) as usize != self.phase,
            );
            self.finished = true;
        } else {
            self.owner.errors.fetch_add(1, Ordering::Relaxed);
        }
        drop(mutation);
    }
    pub(crate) fn finish(self) {
        self.finish_at(now_ns());
    }
    pub(crate) fn reject(mut self) {
        let _mutation = self.owner.mutation();
        let bank = &self.owner.intervals[self.phase][self.kind as usize];
        bank.rejected.fetch_add(1, Ordering::Relaxed);
        bank.outstanding.fetch_sub(1, Ordering::Release);
        self.finished = true;
    }
}
impl Drop for Interval {
    fn drop(&mut self) {
        if !self.finished {
            let _mutation = self.owner.mutation();
            let bank = &self.owner.intervals[self.phase][self.kind as usize];
            bank.censored.fetch_add(1, Ordering::Relaxed);
            bank.outstanding.fetch_sub(1, Ordering::Release);
        }
    }
}

pub(crate) struct Reservation {
    owner: Arc<Component>,
    kind: GaugeKind,
    amount: i64,
}
impl Drop for Reservation {
    fn drop(&mut self) {
        self.owner.change_gauge(self.kind, -self.amount);
    }
}

pub(crate) fn now_ns() -> u64 {
    static ORIGIN: OnceLock<Instant> = OnceLock::new();
    ORIGIN
        .get_or_init(Instant::now)
        .elapsed()
        .as_nanos()
        .min(u64::MAX as u128) as u64
}

fn parse_enabled(raw: Option<&str>) -> Result<bool, &'static str> {
    match raw.map(str::trim) {
        None | Some("") | Some("0") => Ok(false),
        Some("1") => Ok(true),
        _ => Err("WEBTRANSPORT_NATIVE_SEND_PATH_DIAGNOSTICS must be 0 or 1"),
    }
}
pub(crate) fn enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| {
        match parse_enabled(
            std::env::var("WEBTRANSPORT_NATIVE_SEND_PATH_DIAGNOSTICS")
                .ok()
                .as_deref(),
        ) {
            Ok(value) => value,
            Err(message) => {
                crate::warn_invalid_knob(message, "0");
                false
            }
        }
    })
}

mod component;
mod histograms;
mod registry;

pub(crate) use component::Component;
use histograms::{GaugeSnapshot, HistogramSnapshot, PhaseGauge, PhaseHistogram};
#[cfg(test)]
use registry::Registry;
pub(crate) use registry::{control, register};

#[cfg(test)]
#[path = "send_path_diagnostics_tests.rs"]
mod tests;
