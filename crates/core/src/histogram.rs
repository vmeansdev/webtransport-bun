//! Server latency histograms. Store disjoint bins, export cumulative Prometheus counts.
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

const NS: [u64; 22] = [
    1_000,
    5_000,
    10_000,
    25_000,
    50_000,
    100_000,
    250_000,
    500_000,
    1_000_000,
    5_000_000,
    10_000_000,
    20_000_000,
    25_000_000,
    50_000_000,
    100_000_000,
    250_000_000,
    300_000_000,
    500_000_000,
    1_000_000_000,
    2_500_000_000,
    5_000_000_000,
    10_000_000_000,
];

/// Inclusive upper bounds in seconds. The exporter appends +Inf.
pub(crate) const BUCKETS: [f64; NS.len()] = {
    let mut bounds = [0.0; NS.len()];
    let mut i = 0;
    while i < NS.len() {
        bounds[i] = NS[i] as f64 / 1e9;
        i += 1;
    }
    bounds
};

// A reader must never wait for a recorder. A single bank with an odd/even
// sequence would stall every snapshot if a writer paused mid-observation.
// Instead publish the complete next bank, then mirror the changed fields.
// Both banks are identical at the start of the next serialized observation.
#[derive(Default)]
struct Bank {
    bins: [AtomicU64; NS.len() + 1],
    sum_low: AtomicU64,
    sum_high: AtomicU64,
}

impl Bank {
    fn sum(&self) -> u128 {
        let low = self.sum_low.load(Ordering::Acquire);
        let high = self.sum_high.load(Ordering::Acquire);
        (u128::from(high) << 64) | u128::from(low)
    }

    fn set(&self, bin: usize, n: u64, sum: u128) {
        // If a reader sees even one mirrored field, the preceding publication
        // happens before its second count load, forcing it to retry.
        self.bins[bin].store(n, Ordering::Release);
        self.sum_low.store(sum as u64, Ordering::Release);
        self.sum_high.store((sum >> 64) as u64, Ordering::Release);
    }
}

#[derive(Default)]
pub struct LatencyHistogram {
    writer: Mutex<()>,
    // The total is also the generation. Its low bit selects the published bank.
    count: AtomicU64,
    banks: [Bank; 2],
}

impl LatencyHistogram {
    pub fn observe(&self, duration: std::time::Duration) {
        let nanos = duration.as_nanos().min(u64::MAX as u128) as u64;
        let bin = NS.partition_point(|&le| le < nanos);
        let _writer = self.writer.lock().unwrap_or_else(|e| e.into_inner());
        let count = self.count();
        let current = (count & 1) as usize;
        let bank = &self.banks[current];
        let n = bank.bins[bin].load(Ordering::Relaxed) + 1;
        let sum = bank.sum() + u128::from(nanos);
        self.banks[1 - current].set(bin, n, sum);
        self.count.store(count + 1, Ordering::Release);
        bank.set(bin, n, sum);
    }

    pub fn snapshot(&self) -> ([u64; NS.len()], u64, f64) {
        loop {
            let count = self.count();
            let bank = &self.banks[(count & 1) as usize];
            let mut running = 0;
            let cumulative = std::array::from_fn(|i| {
                running += bank.bins[i].load(Ordering::Acquire);
                running
            });
            let sum = bank.sum();
            if self.count() == count {
                return (cumulative, count, sum as f64 / 1e9);
            }
        }
    }

    /// Compare both copies only after all recorders have returned.
    #[cfg(test)]
    pub(crate) fn quiescent_sums_ns(&self) -> [u128; 2] {
        [self.banks[0].sum(), self.banks[1].sum()]
    }

    pub fn count(&self) -> u64 {
        self.count.load(Ordering::Acquire)
    }
}

#[cfg(test)]
#[test]
fn snapshot_does_not_wait_for_unpublished_observation() {
    use std::time::Duration;
    let h = LatencyHistogram::default();
    h.observe(Duration::from_secs(1));
    std::thread::scope(|scope| {
        let writer = h.writer.lock().unwrap();
        // Writer has partially populated the inactive bank before publication.
        h.banks[0].set(0, 1, 1_000_000_123);
        let (tx, rx) = std::sync::mpsc::channel();
        let reader = &h;
        scope.spawn(move || tx.send(reader.snapshot()).unwrap());
        let result = rx.recv_timeout(Duration::from_secs(2));
        drop(writer);
        let (bins, n, sum) = result.expect("snapshot must not block behind a paused writer");
        assert_eq!(bins[0], 0, "inactive bin stays hidden");
        assert_eq!(bins[18], 1, "committed second stays visible");
        assert_eq!(n, 1, "only the published observation counts");
        assert_eq!(sum, 1.0, "pending sum stays hidden");
    });

    // Finish the staged observation through the normal publication path.
    // The total is a shared generation counter, not a per-bank bin value.
    h.observe(Duration::from_nanos(123));
    let (bins, n, sum) = h.snapshot();
    assert_eq!(n, 2, "publication advances the count");
    assert_eq!(bins[0], 1, "published short observation appears");
    assert_eq!(bins[18], 2, "both observations contribute at one second");
    assert_eq!(sum, 1.000_000_123, "published sum includes both durations");
}

#[test]
fn native_seconds_match_integer_nanosecond_vectors() {
    use std::time::Duration;
    // Fixed IEEE-754 encodings from the integer export contract in METRICS.md.
    // These intentionally exercise the same representability boundaries as
    // distributed-scale.test.ts without computing the oracle with snapshot().
    let bits = |ns| {
        let h = LatencyHistogram::default();
        h.observe(Duration::from_nanos(ns));
        h.snapshot().2.to_bits()
    };
    assert_eq!(
        bits(4_500_000_000_000_007),
        0x4151_2a88_0000_0008,
        "half-step export"
    );
    assert_eq!(
        bits(9_007_200_000_000_012),
        0x4161_2e0c_0000_0006,
        "lower gap neighbor"
    );
    assert_eq!(
        bits(9_007_200_000_000_014),
        0x4161_2e0c_0000_0008,
        "upper gap neighbor"
    );
    let h = LatencyHistogram::default();
    h.observe(Duration::from_nanos(u64::MAX));
    h.observe(Duration::from_nanos(2050));
    assert_eq!(
        h.snapshot().2.to_bits(),
        0x4211_2e0b_e826_d696,
        "carry survives conversion"
    );
}

#[test]
fn raw_sum_preserves_single_nanoseconds_across_carry() {
    use std::time::Duration;
    let h = LatencyHistogram::default();
    // METRICS.md caps each observation, then accumulates in u128. At this
    // magnitude binary64 seconds cannot distinguish these adjacent totals.
    h.observe(Duration::from_nanos(u64::MAX) + Duration::from_nanos(1));
    let cap = u128::from(u64::MAX);
    assert_eq!(h.quiescent_sums_ns(), [cap; 2], "per-observation cap");
    h.observe(Duration::from_nanos(1));
    assert_eq!(
        h.quiescent_sums_ns(),
        [cap + 1; 2],
        "exact nanosecond carry"
    );
    h.observe(Duration::from_nanos(1));
    assert_eq!(
        h.quiescent_sums_ns(),
        [cap + 2; 2],
        "single nanosecond above carry"
    );
}
