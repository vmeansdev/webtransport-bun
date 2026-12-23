//! Per-component diagnostic state and exclusive control cuts.

use super::*;

/// One reflector sender or socket owns these cache lines, not a global packet
/// histogram. Hot observations use a per-component atomic mutation gate. A
/// control cut is exclusive with those short mutations, not interval lifetimes.
pub(crate) struct Component {
    pub(super) kind: &'static str,
    pub(super) created_ns: u64,
    pub(super) created_phase: usize,
    pub(super) phase: AtomicU64,
    pub(super) activity: AtomicU64,
    pub(super) errors: AtomicU64,
    pub(super) intervals: [[PhaseHistogram; 5]; PHASE_COUNT],
    pub(super) gauges: [PhaseGauge; 4],
    pub(super) cuts: Mutex<Vec<PhaseCut>>,
}

pub(super) struct Mutation<'a>(&'a Component);
impl Drop for Mutation<'_> {
    fn drop(&mut self) {
        self.0.activity.fetch_sub(1, Ordering::Release);
    }
}
pub(super) struct Exclusive<'a> {
    component: &'a Component,
    sealed: bool,
}
impl Exclusive<'_> {
    pub(super) fn seal(mut self) {
        self.sealed = true;
        self.component.activity.store(CLOSED, Ordering::Release);
    }
}
impl Drop for Exclusive<'_> {
    fn drop(&mut self) {
        if !self.sealed {
            self.component.activity.store(0, Ordering::Release);
        }
    }
}

impl Component {
    #[cfg(test)]
    pub(crate) fn test_armed(kind: &'static str) -> Arc<Self> {
        Arc::new(Self::new_at(kind, 1))
    }

    #[cfg(test)]
    pub(crate) fn test_snapshot(&self) -> serde_json::Value {
        serde_json::to_value(self.snapshot()).unwrap()
    }

    #[cfg(test)]
    pub(crate) fn test_advance(&self, phase: usize) {
        self.advance(phase, now_ns()).unwrap();
    }
    #[cfg(test)]
    pub(super) fn new(kind: &'static str) -> Self {
        Self::new_at(kind, 0)
    }

    pub(super) fn new_at(kind: &'static str, phase: usize) -> Self {
        assert!(phase < PHASE_COUNT);
        Self {
            kind,
            created_ns: now_ns(),
            created_phase: phase,
            phase: AtomicU64::new(phase as u64),
            activity: AtomicU64::new(0),
            errors: AtomicU64::new(0),
            intervals: std::array::from_fn(|_| std::array::from_fn(|_| PhaseHistogram::default())),
            gauges: std::array::from_fn(|_| PhaseGauge {
                state: AtomicU64::new((phase as u64) << (2 * GAUGE_BITS)),
                ..PhaseGauge::default()
            }),
            cuts: Mutex::new(Vec::with_capacity(4)),
        }
    }

    pub(super) fn mutation(&self) -> Option<Mutation<'_>> {
        let mut old = self.activity.load(Ordering::Acquire);
        for _ in 0..MAX_MUTATION_SPINS {
            if old & CLOSED != 0 {
                break;
            }
            if old & EXCLUSIVE == 0 {
                match self.activity.compare_exchange_weak(
                    old,
                    old + 1,
                    Ordering::Acquire,
                    Ordering::Relaxed,
                ) {
                    Ok(_) => return Some(Mutation(self)),
                    Err(actual) => {
                        old = actual;
                        continue;
                    }
                }
            }
            std::hint::spin_loop();
            old = self.activity.load(Ordering::Acquire);
        }
        self.errors.fetch_add(1, Ordering::Relaxed);
        None
    }

    // A busy control cut is retried by the bounded harness; it never waits while
    // holding another component's gate. CAS, rather than an observed zero,
    // linearizes the cut with starts, reservations and releases.
    pub(super) fn try_exclusive(&self) -> Result<Exclusive<'_>, &'static str> {
        self.activity
            .compare_exchange(0, EXCLUSIVE, Ordering::Acquire, Ordering::Relaxed)
            .map(|_| Exclusive {
                component: self,
                sealed: false,
            })
            .map_err(|_| "native diagnostic cut busy; retry within the boundary deadline")
    }

    #[cfg(test)]
    pub(super) fn advance(&self, phase: usize, begin_ns: u64) -> Result<(), &'static str> {
        let _cut = self.try_exclusive()?;
        self.advance_exclusive(phase, begin_ns)
    }

    // Caller owns the exclusive mutation gate and registry control lock. The
    // bracket is the real cut latency, not a fabricated simultaneous host time.
    pub(super) fn advance_exclusive(
        &self,
        phase: usize,
        begin_ns: u64,
    ) -> Result<(), &'static str> {
        let previous = self.phase.load(Ordering::Acquire) as usize;
        if phase == previous {
            return Ok(());
        }
        if phase != previous + 1 || phase >= PHASE_COUNT {
            return Err("native diagnostic phase is out of order");
        }
        for gauge in &self.gauges {
            gauge.advance(phase)?;
        }
        self.phase.store(phase as u64, Ordering::Release);
        // The only update under this lock is one push, so a poisoned list is
        // still whole; recovering it keeps a diagnostic from panicking.
        self.cuts
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(PhaseCut {
                phase: PHASE_NAMES[phase],
                begin_ns: begin_ns.to_string(),
                end_ns: now_ns().max(begin_ns).to_string(),
            });
        Ok(())
    }

    pub(super) fn start_at(self: &Arc<Self>, kind: IntervalKind, ns: u64) -> Option<Interval> {
        let _mutation = self.mutation()?;
        let phase = self.phase.load(Ordering::Acquire) as usize;
        if phase == 0 {
            return None;
        }
        self.intervals[phase][kind as usize].started();
        Some(Interval {
            owner: Arc::clone(self),
            phase,
            kind,
            started_ns: ns,
            finished: false,
        })
    }

    pub(crate) fn start(self: &Arc<Self>, kind: IntervalKind) -> Option<Interval> {
        self.start_at(kind, now_ns())
    }

    pub(crate) fn change_gauge(&self, kind: GaugeKind, delta: i64) {
        let mutation = self.mutation();
        if mutation.is_none() && delta >= 0 {
            return;
        }
        // Even invalidated diagnostics must release already-owned reservations.
        // Failure to enter the gate is counted above, so this cannot prove a pass.
        if self.gauges[kind as usize].change(delta).is_err() {
            self.errors.fetch_add(1, Ordering::Relaxed);
        }
    }

    pub(crate) fn reserve(self: &Arc<Self>, kind: GaugeKind, amount: i64) -> Option<Reservation> {
        let _mutation = self.mutation()?;
        if amount <= 0 || self.gauges[kind as usize].change(amount).is_err() {
            self.errors.fetch_add(1, Ordering::Relaxed);
            return None;
        }
        Some(Reservation {
            owner: Arc::clone(self),
            kind,
            amount,
        })
    }

    pub(super) fn quiescent(&self) -> bool {
        self.gauges
            .iter()
            .all(|gauge| gauge.snapshot().current == 0)
            && self
                .intervals
                .iter()
                .flatten()
                .all(|hist| hist.outstanding.load(Ordering::Acquire) == 0)
    }

    pub(super) fn snapshot(&self) -> ComponentSnapshot {
        ComponentSnapshot {
            kind: self.kind,
            phase: PHASE_NAMES[self.phase.load(Ordering::Acquire) as usize],
            created_ns: self.created_ns.to_string(),
            created_phase: PHASE_NAMES[self.created_phase],
            errors: self.errors.load(Ordering::Acquire),
            // Recovered on poison for the same reason as the push above.
            cuts: self
                .cuts
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clone(),
            phases: (1..PHASE_COUNT)
                .map(|phase| PhaseSnapshot {
                    phase: PHASE_NAMES[phase],
                    intervals: INTERVAL_NAMES
                        .iter()
                        .enumerate()
                        .map(|(kind, &name)| NamedHistogram {
                            name,
                            histogram: self.intervals[phase][kind].snapshot(),
                        })
                        .collect(),
                })
                .collect(),
            gauges: GAUGE_NAMES
                .iter()
                .enumerate()
                .map(|(kind, &name)| NamedGauge {
                    name,
                    gauge: self.gauges[kind].snapshot(),
                })
                .collect(),
        }
    }
}
