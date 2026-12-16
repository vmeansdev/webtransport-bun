//! One clock per generator for tiny, high-rate uniform datagrams. Tokio's
//! millisecond timers cannot reliably deliver a 1 ms period. Only nonblocking
//! datagram submission runs here. Stream and receive work stays on Tokio.
use super::{record_datagram, Counters, DatagramSchedule};
use std::collections::BTreeMap;
use std::sync::atomic::Ordering;
use std::sync::mpsc::{self, RecvTimeoutError, SyncSender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

#[derive(Default)]
struct State {
    sent: u64,
    stopped: bool,
}

#[derive(Default)]
pub(super) struct Registration(Arc<Mutex<State>>);

impl Registration {
    pub(super) fn sent(&self) -> u64 {
        self.0.lock().unwrap().sent
    }
    pub(super) fn stop(&self) -> u64 {
        let mut state = self.0.lock().unwrap();
        state.stopped = true;
        state.sent
    }
}

impl Drop for Registration {
    fn drop(&mut self) {
        self.stop();
    }
}

struct Lane {
    schedule: DatagramSchedule,
    end: Instant,
    state: Arc<Mutex<State>>,
    send: Box<dyn FnMut(u64) -> bool + Send>,
}

impl Lane {
    fn drive(&mut self, counters: &Counters, now: impl Fn() -> Instant) -> bool {
        let mut state = self.state.lock().unwrap();
        let at = now();
        if state.stopped || at >= self.end {
            return false;
        }
        if at >= self.schedule.deadline() {
            let success = (self.send)(state.sent);
            record_datagram(counters, &mut state.sent, 0, success);
            self.schedule.index += 1;
            let skipped = self.schedule.catch_up(now().min(self.end));
            counters.skipped.fetch_add(skipped, Ordering::Relaxed);
        }
        self.schedule.deadline() < self.end
    }
}

type Request = Option<(usize, Lane)>;

fn park_duration(left: Duration) -> Duration {
    left.saturating_sub(Duration::from_micros(150))
}

pub(super) struct Driver {
    tx: SyncSender<Request>,
    worker: thread::JoinHandle<()>,
}
pub(super) struct Clock(SyncSender<Request>, usize);

impl Clock {
    pub(super) fn start_session(
        self,
        schedule: DatagramSchedule,
        end: Instant,
        sender: wtransport::Connection,
        token: Option<String>,
    ) -> Option<Registration> {
        self.register(schedule, end, move |sequence| {
            let payload = match &token {
                Some(id) => format!("{id}:{sequence}"),
                None => format!("load:datagram:{}", super::next_probe_id()),
            };
            sender.send_datagram(payload.as_bytes()).is_ok()
        })
    }

    fn register(
        self,
        schedule: DatagramSchedule,
        end: Instant,
        send: impl FnMut(u64) -> bool + Send + 'static,
    ) -> Option<Registration> {
        let reg = Registration::default();
        let lane = Lane {
            schedule,
            end,
            state: reg.0.clone(),
            send: Box::new(send),
        };
        self.0.try_send(Some((self.1, lane))).ok()?;
        Some(reg)
    }
}

impl Driver {
    pub(super) fn start(sessions: usize, counters: Arc<Counters>) -> std::io::Result<Self> {
        // Exactly one registration per session plus one reserved stop slot.
        let (tx, rx) = mpsc::sync_channel::<Request>(sessions.saturating_add(1));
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
                                    let ((_, id), mut lane) = queue.pop_first().unwrap();
                                    if lane.drive(&counters, Instant::now) {
                                        queue.insert((lane.schedule.deadline(), id), lane);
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
                    queue.insert((lane.schedule.deadline(), id), lane);
                }
            })?;
        Ok(Self { tx, worker })
    }

    pub(super) fn clock(&self, id: usize) -> Clock {
        Clock(self.tx.clone(), id)
    }
    pub(super) fn finish(self) -> Result<(), &'static str> {
        let _ = self.tx.try_send(None);
        drop(self.tx);
        self.worker.join().map_err(|_| "load clock panicked")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn schedule(start: Instant) -> DatagramSchedule {
        DatagramSchedule {
            anchor: start,
            anchor_ns: 0,
            period_ns: 1_000_000,
            burst: 1,
            index: 1,
        }
    }

    #[test]
    fn long_waits_park_until_the_last_150_microseconds() {
        assert_eq!(
            park_duration(Duration::from_millis(1)),
            Duration::from_micros(850)
        );
        assert_eq!(park_duration(Duration::from_micros(150)), Duration::ZERO);
        assert_eq!(park_duration(Duration::ZERO), Duration::ZERO);
    }

    #[test]
    fn one_late_send_skips_missed_ticks_and_stops_before_end() {
        let start = Instant::now();
        let reg = Registration::default();
        let counters = Counters::default();
        let mut lane = Lane {
            schedule: schedule(start),
            end: start + Duration::from_millis(6),
            state: reg.0.clone(),
            send: Box::new(|sequence| {
                assert_eq!(sequence, 0);
                true
            }),
        };
        assert!(lane.drive(&counters, || start));
        assert_eq!(reg.sent(), 0);
        let late = start + Duration::from_micros(3500);
        assert!(lane.drive(&counters, || late));
        assert_eq!(reg.sent(), 1);
        assert_eq!(counters.skipped.load(Ordering::Relaxed), 2);
        assert_eq!(lane.schedule.deadline(), start + Duration::from_millis(4));
        let end = lane.end;
        assert!(!lane.drive(&counters, || end));
        assert_eq!(reg.sent(), 1);
    }

    #[test]
    fn failure_reuses_sequence_and_dropped_registration_prevents_more_sends() {
        let start = Instant::now();
        let reg = Registration::default();
        let counters = Counters::default();
        let mut retry = false;
        let mut lane = Lane {
            schedule: schedule(start),
            end: start + Duration::from_millis(6),
            state: reg.0.clone(),
            send: Box::new(move |sequence| {
                assert_eq!(sequence, 0);
                std::mem::replace(&mut retry, true)
            }),
        };
        assert!(lane.drive(&counters, || start + Duration::from_millis(1)));
        assert_eq!(reg.sent(), 0);
        assert_eq!(counters.datagrams_err.load(Ordering::Relaxed), 1);
        assert!(lane.drive(&counters, || start + Duration::from_millis(2)));
        assert_eq!(reg.sent(), 1);
        drop(reg);
        assert!(!lane.drive(&counters, || start + Duration::from_millis(3)));
        assert_eq!(counters.datagrams_sent.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn shutdown_joins_without_waiting_for_live_clocks_or_pending_deadlines() {
        let driver = Driver::start(1, Arc::new(Counters::default())).unwrap();
        let clock = driver.clock(0);
        let start = Instant::now() + Duration::from_secs(60);
        let reg = driver
            .clock(0)
            .register(schedule(start), start + Duration::from_secs(1), |_| {
                panic!("early send")
            })
            .unwrap();
        driver.finish().unwrap();
        assert_eq!(reg.sent(), 0);
        assert!(clock.register(schedule(start), start, |_| true).is_none());
    }
}
