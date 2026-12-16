//! Server latency histograms. Store disjoint bins, export cumulative Prometheus counts.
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
pub const BUCKETS: [f64; NS.len()] = {
    let mut bounds = [0.0; NS.len()];
    let mut i = 0;
    while i < NS.len() {
        bounds[i] = NS[i] as f64 / 1e9;
        i += 1;
    }
    bounds
};

pub struct LatencyHistogram {
    bins: [AtomicU64; NS.len() + 1],
    sum: AtomicU64,
}

impl Default for LatencyHistogram {
    fn default() -> Self {
        Self {
            bins: std::array::from_fn(|_| AtomicU64::new(0)),
            sum: AtomicU64::new(0),
        }
    }
}

impl LatencyHistogram {
    pub fn observe(&self, duration: std::time::Duration) {
        let nanos = duration.as_nanos().min(u64::MAX as u128) as u64;
        let bin = NS.partition_point(|&le| le < nanos);
        self.sum.fetch_add(nanos, Ordering::Relaxed);
        self.bins[bin].fetch_add(1, Ordering::Relaxed);
    }

    /// Read each bin once. Even during concurrent updates, the total includes
    /// exactly the finite observations exported here plus the overflow bin.
    pub fn snapshot_counts(&self) -> ([u64; NS.len()], u64) {
        let mut count = 0;
        let cumulative = std::array::from_fn(|i| {
            count += self.bins[i].load(Ordering::Relaxed);
            count
        });
        (
            cumulative,
            count + self.bins[NS.len()].load(Ordering::Relaxed),
        )
    }

    pub fn count(&self) -> u64 {
        self.bins.iter().map(|b| b.load(Ordering::Relaxed)).sum()
    }

    pub fn sum_nanos(&self) -> u64 {
        self.sum.load(Ordering::Relaxed)
    }

    pub fn sum_secs(&self) -> f64 {
        self.sum_nanos() as f64 / 1_000_000_000.0
    }
}
