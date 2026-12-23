//! Latency instrumentation shared by the load client and anything that needs to
//! stamp datagrams with a clock the Bun server can also read.
//!
//! Two pieces, both deliberately small so a different axis can reuse them:
//!
//! * [`monotonic_ns`] — a raw `CLOCK_MONOTONIC` read. `std::time::Instant` is
//!   the same clock on Linux but hides its value, and a one-way measurement
//!   across two processes needs the value, not a duration.
//! * [`AtomicHistogram`] — a lock-free log-linear histogram whose bucketing is
//!   byte-for-byte the same as `tools/load/latency-histogram.ts`, so client and
//!   server percentiles are computed by identical arithmetic and can be diffed
//!   without an apology.
//!
//! The stamp layout is fixed by `docs/research/preregistrations/latency.md`.

mod stamp;

pub use stamp::*;

use std::sync::atomic::{AtomicU64, Ordering};

/// Read `CLOCK_MONOTONIC` in nanoseconds. Same counter the Bun side reads
/// through `bun:ffi`, which is the whole reason one-way latency is meaningful.
#[cfg(unix)]
#[expect(
    unsafe_code,
    reason = "std hides CLOCK_MONOTONIC's raw value; one clock_gettime FFI call reads it into a local"
)]
pub fn monotonic_ns() -> u64 {
    let mut ts = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: `ts` is a valid, fully initialized timespec we own for the call.
    let rc = unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts) };
    assert_eq!(rc, 0, "clock_gettime(CLOCK_MONOTONIC) failed");
    (ts.tv_sec as u64) * 1_000_000_000 + (ts.tv_nsec as u64)
}

/// Non-POSIX fallback (the Windows CI leg builds every harness bin): a
/// process-local monotonic clock. Its value is not comparable with another
/// process's, so cross-process one-way latency stamps are only meaningful on
/// unix hosts; in-process durations stay correct.
#[cfg(not(unix))]
pub fn monotonic_ns() -> u64 {
    static ORIGIN: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    ORIGIN
        .get_or_init(std::time::Instant::now)
        .elapsed()
        .as_nanos() as u64
}

const SUB_BITS: u32 = 8;
const SUB: u64 = 1 << SUB_BITS; // 256
const MAX_OCTAVE: u32 = 45;
/// Must equal `HISTOGRAM_BUCKETS` in `tools/load/latency-histogram.ts`.
pub const BUCKETS: usize = ((MAX_OCTAVE - SUB_BITS + 1) as usize + 1) * SUB as usize;

fn bucket_index(ns: u64) -> usize {
    if ns < SUB {
        return ns as usize;
    }
    let octave = 63 - ns.leading_zeros();
    if octave > MAX_OCTAVE {
        return BUCKETS - 1;
    }
    let scale = 1u64 << (octave - SUB_BITS);
    let sub = (ns / scale) - SUB;
    ((octave - SUB_BITS + 1) as usize) * SUB as usize + sub as usize
}

/// Shared across every session task. Relaxed adds on a 9984-slot array: the
/// contention is real but it is nanoseconds against a path that already costs
/// microseconds, and it stays off the critical section a mutex would create.
pub struct AtomicHistogram {
    counts: Vec<AtomicU64>,
    total: AtomicU64,
    negative: AtomicU64,
    min: AtomicU64,
    max: AtomicU64,
    sum: AtomicU64,
}

impl Default for AtomicHistogram {
    fn default() -> Self {
        Self::new()
    }
}

impl AtomicHistogram {
    pub fn new() -> Self {
        Self {
            counts: (0..BUCKETS).map(|_| AtomicU64::new(0)).collect(),
            total: AtomicU64::new(0),
            negative: AtomicU64::new(0),
            min: AtomicU64::new(u64::MAX),
            max: AtomicU64::new(0),
            sum: AtomicU64::new(0),
        }
    }

    /// Record a signed delta. Negatives are counted separately rather than
    /// clamped: a negative one-way latency is a broken clock assumption, and
    /// hiding it as a zero would turn a void run into a good-looking one.
    pub fn record_signed(&self, delta_ns: i64) {
        if delta_ns < 0 {
            self.negative.fetch_add(1, Ordering::Relaxed);
            return;
        }
        self.record(delta_ns as u64);
    }

    pub fn record(&self, ns: u64) {
        self.counts[bucket_index(ns)].fetch_add(1, Ordering::Relaxed);
        self.total.fetch_add(1, Ordering::Relaxed);
        self.sum.fetch_add(ns, Ordering::Relaxed);
        self.min.fetch_min(ns, Ordering::Relaxed);
        self.max.fetch_max(ns, Ordering::Relaxed);
    }

    /// The exact JSON shape `LatencyHistogram.fromJson` consumes, so the client
    /// histogram and the server histogram are read by one implementation.
    ///
    /// Sparse: 9,984 slots of which a step fills a few hundred. The bucketing is
    /// stamped into the document so a fragment written by one build can never be
    /// read as if it came from another.
    ///
    /// `count` is the sum of the buckets this very pass emitted, never the
    /// separate `total` counter. `record` is five independent relaxed atomics,
    /// so a snapshot taken while sessions are still sending can see a `total`
    /// that its bucket array does not support — and a percentile reader given a
    /// rank its buckets cannot reach walks off the end and reports the maximum.
    /// The counter is still published as `recordedTotal`: equal to `count` for a
    /// quiesced producer, and the size of the gap is the evidence when it isn't.
    /// `minNs`/`maxNs`/`sumNs` are loaded after the sweep and may belong to a
    /// marginally later instant; no pre-registered rule reads them.
    pub fn to_json(&self) -> String {
        let mut buckets = String::with_capacity(1024);
        buckets.push('[');
        let mut written = 0usize;
        let mut summed = 0u64;
        for (i, slot) in self.counts.iter().enumerate() {
            let count = slot.load(Ordering::Relaxed);
            if count == 0 {
                continue;
            }
            if written > 0 {
                buckets.push(',');
            }
            buckets.push_str(&format!("[{i},{count}]"));
            written += 1;
            summed += count;
        }
        buckets.push(']');
        let total = self.total.load(Ordering::Relaxed);
        let min = if summed == 0 {
            0
        } else {
            self.min.load(Ordering::Relaxed)
        };
        format!(
            concat!(
                "{{\"version\":2,\"subBits\":{},\"maxOctave\":{},\"buckets\":{},",
                "\"count\":{},\"recordedTotal\":{},\"negative\":{},",
                "\"minNs\":{},\"maxNs\":{},\"sumNs\":{}}}"
            ),
            SUB_BITS,
            MAX_OCTAVE,
            buckets,
            summed,
            total,
            self.negative.load(Ordering::Relaxed),
            min,
            self.max.load(Ordering::Relaxed),
            self.sum.load(Ordering::Relaxed)
        )
    }
}

#[cfg(test)]
#[path = "latency_probe_tests.rs"]
mod tests;
