//! Per-phase latency histograms and high-water gauges.

use super::*;

#[derive(Default)]
pub(super) struct PhaseHistogram {
    buckets: [AtomicU64; BUCKET_COUNT],
    crossed_phase: AtomicU64,
    pub(super) outstanding: AtomicU64,
    pub(super) censored: AtomicU64,
    pub(super) rejected: AtomicU64,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct HistogramSnapshot {
    pub(super) count: u64,
    pub(super) buckets: Vec<u64>,
    pub(super) crossed_phase: u64,
    pub(super) outstanding: u64,
    pub(super) censored: u64,
    pub(super) rejected: u64,
    pub(super) overflow: u64,
}

impl PhaseHistogram {
    pub(super) fn observe(&self, ns: u64, crossed: bool) {
        // Integer ceil(log2(ns / 1000)); exactly one bucket update per event.
        let bucket = if ns <= 1_000 {
            0
        } else {
            (64 - ((ns - 1) / 1_000).leading_zeros()) as usize
        }
        .min(BUCKET_COUNT - 1);
        self.buckets[bucket].fetch_add(1, Ordering::Relaxed);
        if crossed {
            self.crossed_phase.fetch_add(1, Ordering::Relaxed);
        }
    }

    pub(super) fn started(&self) {
        self.outstanding.fetch_add(1, Ordering::Relaxed);
    }

    pub(super) fn completed(&self, ns: u64, crossed: bool) {
        self.observe(ns, crossed);
        self.outstanding.fetch_sub(1, Ordering::Release);
    }

    pub(super) fn snapshot(&self) -> HistogramSnapshot {
        let outstanding = self.outstanding.load(Ordering::Acquire);
        let buckets: Vec<u64> = self
            .buckets
            .iter()
            .map(|count| count.load(Ordering::Relaxed))
            .collect();
        HistogramSnapshot {
            count: buckets.iter().sum(),
            overflow: buckets[BUCKET_COUNT - 1],
            buckets,
            outstanding,
            crossed_phase: self.crossed_phase.load(Ordering::Relaxed),
            censored: self.censored.load(Ordering::Relaxed),
            rejected: self.rejected.load(Ordering::Relaxed),
        }
    }
}

/// Counts diagnostic ownership reservations, not the internal channel length.
/// The same CAS linearizes live count, current phase and its high-water mark.
/// Phase transitions/readout are serialized by the component registry; packet
/// updates do not take that lock. Finished phase maxima are never reset/deltaed.
#[derive(Default)]
pub(super) struct PhaseGauge {
    pub(super) state: AtomicU64,
    pub(super) sealed_high_water: [AtomicU64; PHASE_COUNT],
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct GaugeSnapshot {
    pub(super) current: u64,
    pub(super) phase: usize,
    pub(super) phase_high_water: Vec<u64>,
}

impl PhaseGauge {
    pub(super) fn advance(&self, next_phase: usize) -> Result<(), &'static str> {
        let mut old = self.state.load(Ordering::Acquire);
        loop {
            let phase = (old >> (2 * GAUGE_BITS)) as usize;
            if phase == next_phase {
                return Ok(());
            }
            if next_phase != phase + 1 || next_phase >= PHASE_COUNT {
                return Err("diagnostic gauge phase must advance by one");
            }
            let current = old & GAUGE_MASK;
            let high_water = (old >> GAUGE_BITS) & GAUGE_MASK;
            let next =
                ((next_phase as u64) << (2 * GAUGE_BITS)) | (current << GAUGE_BITS) | current;
            match self
                .state
                .compare_exchange_weak(old, next, Ordering::AcqRel, Ordering::Acquire)
            {
                Ok(_) => {
                    self.sealed_high_water[phase].store(high_water, Ordering::Release);
                    return Ok(());
                }
                Err(actual) => old = actual,
            }
        }
    }

    pub(super) fn change(&self, delta: i64) -> Result<(), &'static str> {
        let mut old = self.state.load(Ordering::Acquire);
        loop {
            let current = old & GAUGE_MASK;
            let next_count = current
                .checked_add_signed(delta)
                .filter(|&value| value <= GAUGE_MASK)
                .ok_or("diagnostic ownership gauge underflow/overflow")?;
            let next_max = ((old >> GAUGE_BITS) & GAUGE_MASK).max(next_count);
            let next = (old & !(GAUGE_MASK | (GAUGE_MASK << GAUGE_BITS)))
                | (next_max << GAUGE_BITS)
                | next_count;
            match self
                .state
                .compare_exchange_weak(old, next, Ordering::AcqRel, Ordering::Acquire)
            {
                Ok(_) => return Ok(()),
                Err(actual) => old = actual,
            }
        }
    }

    pub(super) fn snapshot(&self) -> GaugeSnapshot {
        let state = self.state.load(Ordering::Acquire);
        let phase = (state >> (2 * GAUGE_BITS)) as usize;
        let mut phase_high_water: Vec<u64> = self
            .sealed_high_water
            .iter()
            .map(|value| value.load(Ordering::Acquire))
            .collect();
        phase_high_water[phase] = (state >> GAUGE_BITS) & GAUGE_MASK;
        GaugeSnapshot {
            current: state & GAUGE_MASK,
            phase,
            phase_high_water,
        }
    }
}
