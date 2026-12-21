//! One clock per generator for mixed or high-rate uniform datagrams. Tokio's
//! millisecond timers cannot reliably deliver a 1 ms period. Only nonblocking
//! datagram submission runs here. Stream and receive work stays on Tokio.
use super::{ArrivalProfile, Counters, DatagramSchedule, record_datagram};
use std::collections::BTreeMap;
use std::sync::atomic::Ordering;
use std::sync::mpsc::{self, RecvTimeoutError, SyncSender};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

// Waiting for stream FIN acknowledgements must not stop mixed-load sends.
pub(super) fn eligible(
    arrival: ArrivalProfile,
    stamped: bool,
    payload: usize,
    rate: u64,
    streams: u64,
) -> bool {
    arrival == ArrivalProfile::Uniform
        && !stamped
        && payload == 0
        && (rate >= 1000 || (rate > 0 && streams > 0))
}

// Keep the original timer window for newly independent low-rate sends.
pub(super) fn align_window(direct: bool, rate: u64) -> bool {
    direct && rate >= 200
}

#[derive(Default)]
struct State {
    sent: u64,
    stopped: bool,
    outstanding: u64,
}

/// Lane counters stay consistent between statements, so a clock thread that
/// panicked while holding one leaves nothing to refuse: `Driver::finish`
/// already reports that panic, and recovering here keeps it from cascading
/// into every session and from aborting in `Registration::drop`.
fn lock(state: &Mutex<State>) -> MutexGuard<'_, State> {
    state.lock().unwrap_or_else(PoisonError::into_inner)
}

#[derive(Default)]
pub(super) struct Registration(Arc<Mutex<State>>, Arc<Counters>);

impl Registration {
    pub(super) fn sent(&self) -> u64 {
        lock(&self.0).sent
    }
    pub(super) fn complete(self) -> u64 {
        self.stop()
    }
    fn stop(&self) -> u64 {
        let mut state = lock(&self.0);
        state.stopped = true;
        let tail = std::mem::take(&mut state.outstanding);
        if tail != 0 {
            self.1.skipped.fetch_add(tail, Ordering::Relaxed);
            self.1.expired.fetch_add(tail, Ordering::Relaxed);
        }
        state.sent
    }
}

impl Drop for Registration {
    fn drop(&mut self) {
        self.stop();
    }
}

struct Lane {
    skip_stale: bool,
    schedule: DatagramSchedule,
    end: Instant,
    eligible: Instant,
    state: Arc<Mutex<State>>,
    send: Box<dyn FnMut(u64) -> bool + Send>,
}

impl Lane {
    fn drive(&mut self, counters: &Counters, mut now: impl FnMut() -> Instant) -> bool {
        let mut state = lock(&self.state);
        let at = now();
        if state.stopped || at >= self.end {
            return false;
        }
        if at >= self.eligible {
            let period = self.schedule.period_ns;
            let lag = at.duration_since(self.schedule.deadline()).as_nanos() as u64;
            counters.max_lag_ns.fetch_max(lag, Ordering::Relaxed);
            if lag >= period {
                counters.late_sends.fetch_add(1, Ordering::Relaxed);
                if self.skip_stale {
                    // A stalled low-rate clock owes only the current slot.
                    // Never replay prior periods or extend the session.
                    let stale = (lag / period).min(state.outstanding);
                    self.schedule.index += stale;
                    state.outstanding -= stale;
                    counters.skipped.fetch_add(stale, Ordering::Relaxed);
                    if state.outstanding == 0 {
                        return false;
                    }
                }
            }
            let success = (self.send)(state.sent);
            record_datagram(counters, &mut state.sent, 0, success);
            self.schedule.index += 1;
            // Recover phase gradually, never in a burst. Preserve absolute
            // deadlines and skip stale work that cannot fit in the window.
            let finished = now();
            counters.max_submit_ns.fetch_max(
                finished.duration_since(at).as_nanos() as u64,
                Ordering::Relaxed,
            );
            let remaining = self.end.saturating_duration_since(finished);
            let spacing = Duration::from_nanos(period - period / 5);
            // The cutoff is exclusive. A late lane can still use every slot
            // strictly before it, even when it cannot fully regain its phase.
            let capacity = remaining.as_nanos().saturating_sub(1) / spacing.as_nanos();
            let pending = state.outstanding.saturating_sub(1);
            let skipped = if lag > period.saturating_mul(250) {
                self.schedule.catch_up(finished).min(pending)
            } else {
                let excess = (pending as u128).saturating_sub(capacity) as u64;
                self.schedule.index += excess;
                excess
            };
            self.eligible = self.schedule.deadline().max(finished + spacing);
            state.outstanding = state.outstanding.saturating_sub(1 + skipped);
            counters.skipped.fetch_add(skipped, Ordering::Relaxed);
        }
        state.outstanding > 0 && self.eligible < self.end
    }
}

type Request = Option<(usize, Lane)>;

fn park_duration(left: Duration) -> Duration {
    park_with_slack(left, cfg!(target_os = "macos"))
}

fn park_with_slack(left: Duration, coalesced: bool) -> Duration {
    let park = left.saturating_sub(Duration::from_micros(150));
    // On macOS a 1.45 ms channel timeout took ~2.18 ms at the median.
    // Recheck the absolute deadline after a shorter interruptible park.
    // Keep the 150 us spin limit and the existing per-lane spacing.
    if coalesced && left > Duration::from_millis(1) {
        park / 2
    } else {
        park
    }
}

pub(super) struct Driver {
    tx: SyncSender<Request>,
    counters: Arc<Counters>,
    worker: thread::JoinHandle<()>,
}
pub(super) struct Clock(SyncSender<Request>, usize, Arc<Counters>);

impl Clock {
    pub(super) fn start_session(
        self,
        schedule: DatagramSchedule,
        start: Instant,
        end: Instant,
        rate: u64,
        sender: wtransport::Connection,
        token: Option<String>,
    ) -> Option<Registration> {
        // One buffer for the session's datagrams: this runs on the load clock's
        // thread once per datagram.
        let mut payload = String::new();
        self.register_rate(schedule, start, end, rate, move |sequence| {
            let bytes = match &token {
                Some(id) => super::text_payload(&mut payload, format_args!("{id}:{sequence}")),
                None => super::text_payload(
                    &mut payload,
                    format_args!("load:datagram:{}", super::next_probe_id()),
                ),
            };
            sender.send_datagram(bytes).is_ok()
        })
    }

    fn register_rate(
        self,
        schedule: DatagramSchedule,
        start: Instant,
        end: Instant,
        rate: u64,
        send: impl FnMut(u64) -> bool + Send + 'static,
    ) -> Option<Registration> {
        let reg = Registration(Default::default(), self.2.clone());
        let first = schedule.deadline();
        // A truncated period can add an extra slot before cutoff.
        let window_ns = end.saturating_duration_since(start).as_nanos();
        lock(&reg.0).outstanding = (window_ns * u128::from(rate)).div_ceil(1_000_000_000) as u64;
        let lane = Lane {
            skip_stale: rate < 200,
            eligible: first,
            schedule,
            end,
            state: reg.0.clone(),
            send: Box::new(send),
        };
        if self.0.try_send(Some((self.1, lane))).is_err() {
            self.2.datagrams_err.fetch_add(1, Ordering::Relaxed);
            return None;
        }
        Some(reg)
    }
}

impl Driver {
    pub(super) fn start(sessions: usize, counters: Arc<Counters>) -> std::io::Result<Self> {
        // Exactly one registration per session plus one reserved stop slot.
        let (tx, rx) = mpsc::sync_channel::<Request>(sessions.saturating_add(1));
        let totals = counters.clone();
        let worker = thread::Builder::new()
            .name("load-clock".into())
            .spawn(move || {
                let mut queue = BTreeMap::<(Instant, usize), Lane>::new();
                loop {
                    let request = match queue.first_key_value() {
                        Some(((at, _), _)) => {
                            // A kernel timer per five-microsecond gap loses entire
                            // periods on virtualized hosts. Park for long gaps, then
                            // spin only inside the final bounded precision window.
                            let left = at.saturating_duration_since(Instant::now());
                            let park = park_duration(left);
                            // After a stall even staggered lanes can cluster. A
                            // sub-ms kernel sleep can then overshoot the next
                            // full period and keep every lane clustered.
                            if !park.is_zero() && left <= Duration::from_millis(1) {
                                match rx.try_recv() {
                                    Ok(Some((id, lane))) => {
                                        queue.insert((lane.eligible, id), lane);
                                    }
                                    Ok(None) | Err(mpsc::TryRecvError::Disconnected) => break,
                                    Err(mpsc::TryRecvError::Empty) => thread::yield_now(),
                                }
                                continue;
                            }
                            if park.is_zero() {
                                while Instant::now() < *at {
                                    std::hint::spin_loop();
                                }
                            }
                            match rx.recv_timeout(park) {
                                Ok(req) => req,
                                Err(RecvTimeoutError::Disconnected) => break,
                                Err(RecvTimeoutError::Timeout) => {
                                    if !park.is_zero() {
                                        continue;
                                    }
                                    let Some(((_, id), mut lane)) = queue.pop_first() else {
                                        continue;
                                    };
                                    if lane.drive(&counters, Instant::now) {
                                        queue.insert((lane.eligible, id), lane);
                                    }
                                    continue;
                                }
                            }
                        }
                        None => match rx.recv() {
                            Ok(req) => req,
                            Err(_) => break,
                        },
                    };
                    let Some((id, lane)) = request else { break };
                    queue.insert((lane.eligible, id), lane);
                }
            })?;
        Ok(Self {
            tx,
            worker,
            counters: totals,
        })
    }

    pub(super) fn clock(&self, id: usize) -> Clock {
        Clock(self.tx.clone(), id, self.counters.clone())
    }
    pub(super) fn finish(self) -> Result<(), &'static str> {
        let _ = self.tx.try_send(None);
        drop(self.tx);
        self.worker.join().map_err(|_| "load clock panicked")
    }
}

#[cfg(test)]
#[path = "deadline_tests.rs"]
mod tests;
