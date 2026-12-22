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
        park_with_slack(Duration::from_millis(2), false),
        Duration::from_micros(1850)
    );
    assert_eq!(park_duration(Duration::from_micros(150)), Duration::ZERO);
    assert_eq!(park_duration(Duration::ZERO), Duration::ZERO);
    let slot = Duration::from_millis(2);
    assert_eq!(
        park_with_slack(slot, true),
        Duration::from_micros(925),
        "coalesced timer must wake before the next slot"
    );
    assert_eq!(
        park_with_slack(Duration::from_millis(1), true),
        Duration::from_micros(850)
    );
    assert_eq!(
        park_duration(slot),
        Duration::from_micros(if cfg!(target_os = "macos") { 925 } else { 1850 })
    );
}

#[test]
fn late_send_skips_only_the_slot_that_cannot_fit_before_end() {
    let start = Instant::now();
    let reg = Registration::default();
    let counters = Counters::default();
    reg.0.lock().unwrap().outstanding = 5;
    let (tx, sequences) = mpsc::channel();
    let mut lane = Lane {
        skip_stale: false,
        schedule: schedule(start),
        eligible: schedule(start).deadline(),
        end: start + Duration::from_millis(6),
        state: reg.0.clone(),
        send: Box::new(move |sequence| tx.send(sequence).is_ok()),
    };
    assert!(lane.drive(&counters, || start));
    assert_eq!(reg.sent(), 0);
    let late = start + Duration::from_micros(3500);
    assert!(lane.drive(&counters, || late));
    assert_eq!(reg.sent(), 1);
    assert_eq!(counters.skipped.load(Ordering::Relaxed), 1);
    assert_eq!(lane.schedule.deadline(), start + Duration::from_millis(3));
    for us in [4300, 5100, 5900] {
        assert_eq!(lane.eligible, start + Duration::from_micros(us));
        assert_eq!(
            lane.drive(&counters, || start + Duration::from_micros(us)),
            us < 5900
        );
    }
    assert_eq!(reg.complete(), 4);
    assert_eq!(
        sequences.try_iter().collect::<Vec<_>>(),
        [0, 1, 2, 3],
        "catch-up sequence must be contiguous"
    );
}

#[test]
fn failure_reuses_sequence_and_dropped_registration_prevents_more_sends() {
    let start = Instant::now();
    let reg = Registration::default();
    let counters = Counters::default();
    let (tx, sequences) = mpsc::channel();
    let mut retry = false;
    reg.0.lock().unwrap().outstanding = 5;
    let mut lane = Lane {
        skip_stale: false,
        schedule: schedule(start),
        eligible: schedule(start).deadline(),
        end: start + Duration::from_millis(6),
        state: reg.0.clone(),
        send: Box::new(move |sequence| {
            let _ = tx.send(sequence);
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
    assert_eq!(
        sequences.try_iter().collect::<Vec<_>>(),
        [0, 0],
        "retry must reuse the failed sequence"
    );
    assert_eq!(counters.datagrams_sent.load(Ordering::Relaxed), 1);
}

#[test]
fn shutdown_joins_without_waiting_for_live_clocks_or_pending_deadlines() {
    let driver = Driver::start(1, Arc::new(Counters::default())).unwrap();
    let clock = driver.clock(0);
    let start = Instant::now() + Duration::from_secs(60);
    let reg = driver
        .clock(0)
        .register(schedule(start), start + Duration::from_secs(1), |_| true)
        .unwrap();
    let (done, completion) = mpsc::channel();
    let worker = thread::spawn(move || done.send(driver.finish()).unwrap());
    completion
        .recv_timeout(Duration::from_secs(3))
        .expect("shutdown waited on a future deadline")
        .unwrap();
    worker.join().unwrap();
    assert_eq!(reg.sent(), 0);
    assert!(
        clock
            .register(schedule(start), start + Duration::from_secs(1), |_| true)
            .is_none()
    );
}
#[test]
fn short_stalls_recover_gradually_with_no_early_or_extra_send() {
    let start = Instant::now();
    let reg = Registration::default();
    reg.0.lock().unwrap().outstanding = 20;
    let counters = Counters::default();
    let mut lane = Lane {
        skip_stale: false,
        schedule: schedule(start),
        eligible: schedule(start).deadline(),
        end: start + Duration::from_millis(21),
        state: reg.0.clone(),
        send: Box::new(|_| true),
    };
    let late = start + Duration::from_millis(3);
    assert!(lane.drive(&counters, || late));
    assert_eq!(reg.sent(), 1);
    assert_eq!(lane.eligible, late + Duration::from_micros(800));
    assert!(lane.drive(&counters, || late + Duration::from_micros(799)));
    assert_eq!(reg.sent(), 1);
    for sequence in 1..20 {
        let at = lane.eligible;
        assert!(at >= start + Duration::from_millis(sequence + 1));
        assert_eq!(lane.drive(&counters, || at), sequence < 19);
        assert!(lane.eligible >= at + Duration::from_micros(800));
    }
    assert_eq!(lane.eligible, lane.end);
    assert_eq!(reg.complete(), 20);
    assert_eq!(counters.skipped.load(Ordering::Relaxed), 0);
    assert_eq!(counters.max_lag_ns.load(Ordering::Relaxed), 2_000_000);
    assert_eq!(counters.late_sends.load(Ordering::Relaxed), 6);
}

#[test]
fn end_before_dispatch_accounts_for_every_pending_slot() {
    let (tx, rx) = mpsc::sync_channel(1);
    let start = Instant::now();
    let counters = Arc::new(Counters::default());
    let end = start + Duration::from_millis(6);
    let reg = Clock(tx, 0, counters.clone())
        .register(schedule(start), end, |_| true)
        .unwrap();
    let (_, mut lane) = rx.try_recv().unwrap().unwrap();
    assert!(lane.drive(&counters, || start + Duration::from_millis(1)));
    assert!(!lane.drive(&counters, || end));
    assert_eq!(reg.complete(), 1);
    assert_eq!(counters.expired.load(Ordering::Relaxed), 4);
    assert_eq!(counters.skipped.load(Ordering::Relaxed), 4);
    assert_eq!(counters.datagrams_sent.load(Ordering::Relaxed), 1);
}

#[test]
fn completing_last_submission_at_cutoff_cannot_invent_an_extra_skip() {
    let (tx, rx) = mpsc::sync_channel(1);
    let start = Instant::now();
    let counters = Arc::new(Counters::default());
    let end = start + Duration::from_millis(2);
    let reg = Clock(tx, 0, counters.clone())
        .register(schedule(start), end, |_| true)
        .unwrap();
    let (_, mut lane) = rx.try_recv().unwrap().unwrap();
    let mut times = [start + Duration::from_micros(1250), end].into_iter();
    assert!(!lane.drive(&counters, || times.next().unwrap()));
    assert_eq!(reg.complete(), 1);
    assert_eq!(
        counters.max_submit_ns.load(Ordering::Relaxed),
        750_000,
        "submission spans entry to finish"
    );
    assert_eq!(
        counters.max_lag_ns.load(Ordering::Relaxed),
        250_000,
        "lag ends at entry"
    );
    assert_eq!(counters.skipped.load(Ordering::Relaxed), 0);
}

#[test]
fn mixed_clock_preserves_other_arrival_contracts() {
    use ArrivalProfile::*;
    assert!(eligible(Uniform, false, 0, 200, 2));
    assert!(eligible(Uniform, false, 0, 1000, 0));
    for rate in [1, 5, 10, 15, 199] {
        assert!(eligible(Uniform, false, 0, rate, 2));
        assert!(!eligible(Uniform, false, 0, rate, 0));
    }
    assert!(!eligible(Uniform, false, 0, 0, 2));
    assert!(!eligible(Uniform, false, 0, 200, 0));
    assert!(!eligible(Uniform, true, 0, 200, 2));
    assert!(!eligible(Uniform, false, 32, 200, 2));
    assert!(!eligible(Tick, false, 0, 200, 2));
}

#[test]
fn rejected_registration_charges_the_whole_window_and_one_error() {
    let (tx, _rx) = mpsc::sync_channel(0);
    let counters = Arc::new(Counters::default());
    let start = Instant::now();
    assert!(
        Clock(tx, 0, counters.clone())
            .register(
                schedule(start),
                start + Duration::from_millis(6),
                |_| panic!("unexpected send")
            )
            .is_none()
    );
    assert_eq!(counters.datagrams_err.load(Ordering::Relaxed), 1);
    assert_eq!(counters.skipped.load(Ordering::Relaxed), 5);
    assert_eq!(counters.expired.load(Ordering::Relaxed), 5);
}

#[test]
fn mixed_clock_runs_while_session_waits_for_stream_and_accounts_cancel() {
    let counters = Arc::new(Counters::default());
    let driver = Driver::start(1, counters.clone()).unwrap();
    let (tx, rx) = mpsc::channel();
    let start = Instant::now();
    let mut grid = schedule(start);
    grid.period_ns = 5_000_000;
    let reg = driver
        .clock(0)
        .register(grid, start + Duration::from_millis(5005), move |seq| {
            if seq == 2 {
                tx.send(seq).unwrap();
            }
            true
        })
        .unwrap();
    // The session thread cannot poll sends while awaiting the simulated FIN.
    assert_eq!(rx.recv_timeout(Duration::from_secs(2)).unwrap(), 2);
    drop(reg);
    let sent = counters.datagrams_sent.load(Ordering::Relaxed);
    driver.finish().unwrap();
    assert!(sent >= 3);
    assert_eq!(counters.datagrams_sent.load(Ordering::Relaxed), sent);
    assert_eq!(sent + counters.skipped.load(Ordering::Relaxed), 1000);
}

#[test]
fn spacing_begins_at_completion_and_cancellation_accounts_remaining_slots_once() {
    let (tx, rx) = mpsc::sync_channel(1);
    let start = Instant::now();
    let counters = Arc::new(Counters::default());
    let reg = Clock(tx, 0, counters.clone())
        .register(schedule(start), start + Duration::from_millis(6), |seq| {
            assert_eq!(seq, 0, "cancelled lane submitted again");
            true
        })
        .unwrap();
    let (_, mut lane) = rx.try_recv().unwrap().unwrap();
    let mut times = [
        start + Duration::from_millis(1),
        start + Duration::from_micros(1500),
    ]
    .into_iter();
    assert!(lane.drive(&counters, || times.next().unwrap()));
    let next = start + Duration::from_micros(2300);
    assert_eq!(
        lane.eligible, next,
        "spacing must begin at submission completion"
    );
    assert_eq!(reg.complete(), 1);
    // Late enough that a lane still running would count a late send.
    let late = start + Duration::from_micros(4500);
    assert!(!lane.drive(&counters, || late));
    assert_eq!(
        counters.late_sends.load(Ordering::Relaxed),
        0,
        "cancelled lane counted a late send"
    );
    assert_eq!(counters.datagrams_sent.load(Ordering::Relaxed), 1);
    assert_eq!(counters.expired.load(Ordering::Relaxed), 4);
    assert_eq!(counters.skipped.load(Ordering::Relaxed), 4);
}

#[test]
fn stale_policy_switches_only_beyond_250_periods() {
    for (lag_ns, skipped) in [(250_000_000, 0), (250_000_001, 250)] {
        let (tx, rx) = mpsc::sync_channel(1);
        let start = Instant::now();
        let counters = Arc::new(Counters::default());
        let reg = Clock(tx, 0, counters.clone())
            .register(schedule(start), start + Duration::from_millis(2001), |_| {
                true
            })
            .unwrap();
        let (_, mut lane) = rx.try_recv().unwrap().unwrap();
        let late = start + Duration::from_nanos(1_000_000 + lag_ns);
        assert!(lane.drive(&counters, || late));
        assert_eq!(reg.sent(), 1);
        assert_eq!(
            counters.skipped.load(Ordering::Relaxed),
            skipped,
            "stale cutoff lag={lag_ns}"
        );
        assert_eq!(lane.schedule.index, 2 + skipped);
    }
}

impl Clock {
    fn register(
        self,
        schedule: DatagramSchedule,
        end: Instant,
        send: impl FnMut(u64) -> bool + Send + 'static,
    ) -> Option<Registration> {
        assert_eq!(1_000_000_000 % schedule.period_ns, 0);
        let rate = 1_000_000_000 / schedule.period_ns;
        self.register_rate(schedule, schedule.deadline(), end, rate, send)
    }
}

#[test]
fn truncated_period_cannot_create_a_phantom_datagram() {
    for rate in [15u64, 17, 200, 201, 1000, 1001] {
        let start = Instant::now();
        let mut grid = schedule(start);
        grid.period_ns = 1_000_000_000 / rate;
        let end = grid.deadline() + Duration::from_secs(60);
        let (tx, rx) = mpsc::sync_channel(1);
        let counters = Arc::new(Counters::default());
        let reg = Clock(tx, 0, counters.clone())
            .register_rate(grid, grid.deadline(), end, rate, |_| true)
            .unwrap();
        let (_, mut lane) = rx.try_recv().unwrap().unwrap();
        let count = rate * 60;
        let assigned = reg.0.lock().unwrap().outstanding;
        assert_eq!(assigned, count, "scheduled count must be exact");
        for i in 1..=count {
            let at = lane.eligible;
            assert!(at < end);
            assert_eq!(
                lane.drive(&counters, || at),
                i < count,
                "stop after the final assigned slot"
            );
        }
        assert_eq!(reg.complete(), count);
        assert_eq!(counters.skipped.load(Ordering::Relaxed), 0);
    }
}

#[test]
fn phased_clock_stops_at_assigned_slots_even_after_a_failed_submission() {
    // At 3 Hz, phases of 100ms and 800ms leave three and one slots.
    // These counts follow directly from the exact fractional period.
    for (phase, count) in [(100, 3_u64), (800, 1), (1000, 0)] {
        let start = Instant::now();
        let mut grid = schedule(start + Duration::from_millis(phase));
        grid.index = 0;
        grid.period_ns = 333_333_333;
        let (tx, rx) = mpsc::sync_channel(1);
        let counters = Arc::new(Counters::default());
        let attempts = Arc::new(Mutex::new(Vec::new()));
        let log = attempts.clone();
        let reg = Clock(tx, 0, counters.clone())
            .register_rate(
                grid,
                grid.deadline(),
                start + Duration::from_secs(1),
                3,
                move |seq| {
                    let mut ids = log.lock().unwrap();
                    ids.push(seq);
                    ids.len() != 1
                },
            )
            .unwrap();
        let (_, mut lane) = rx.try_recv().unwrap().unwrap();
        assert_eq!(
            reg.0.lock().unwrap().outstanding,
            count,
            "phase-adjusted slots"
        );
        for slot in 0..count {
            let at = lane.eligible;
            assert_eq!(
                lane.drive(&counters, || at),
                slot + 1 < count,
                "bounded phase"
            );
        }
        assert_eq!(
            reg.complete(),
            count.saturating_sub(1),
            "only successful submissions"
        );
        assert_eq!(
            counters.datagrams_err.load(Ordering::Relaxed),
            u64::from(count > 0)
        );
        assert_eq!(
            *attempts.lock().unwrap(),
            match count {
                3 => vec![0, 0, 1],
                1 => vec![0],
                _ => vec![],
            },
            "retry uses unconsumed sequence"
        );
    }
}

#[test]
fn a_poisoned_lane_still_stops_and_charges_its_tail() {
    let counters = Arc::new(Counters::default());
    let reg = Registration(Default::default(), counters.clone());
    lock(&reg.0).outstanding = 3;
    let lane = reg.0.clone();
    let _ = thread::spawn(move || {
        let _held = lane.lock().unwrap();
        panic!("poison the lane as a panicking clock thread would");
    })
    .join();
    assert!(reg.0.is_poisoned());
    // Dropping, not completing: this is the path that runs during unwinding,
    // and the first lock after the poison, so a panic here fails, not aborts.
    drop(reg);
    assert_eq!(counters.skipped.load(Ordering::Relaxed), 3);
    assert_eq!(counters.expired.load(Ordering::Relaxed), 3);
}

#[test]
fn low_rates_preserve_readiness_phase_and_period_count() {
    let now = Instant::now();
    for rate in [1, 5, 10, 15, 199] {
        let period = 1_000_000_000 / rate;
        for offset in [0, 1, period - 1, period, period + 1] {
            let ready = now + Duration::from_nanos(offset);
            let mut original = schedule(now + Duration::from_nanos(1));
            original.period_ns = period;
            let mut assigned = original;
            assert_eq!(original.window_start(ready, false), ready);
            let start = assigned.window_start(ready, align_window(true, rate));
            assert_eq!(start, ready, "low-rate readiness shifted");
            assert_eq!(assigned.deadline(), original.deadline());
            let end = ready + Duration::from_secs(60);
            let (tx, _rx) = mpsc::sync_channel(1);
            let reg = Clock(tx, 0, Arc::default())
                .register_rate(assigned, start, end, rate, |_| true)
                .unwrap();
            assert_eq!(
                lock(&reg.0).outstanding,
                60 * rate,
                "phase changed assigned slots"
            );
        }
    }
    assert!(align_window(true, 200));
    assert!(align_window(true, 1000));
    assert!(!align_window(false, 200));
}

#[test]
fn low_rate_stall_discards_past_slots_and_accounts_the_cutoff_once() {
    let start = Instant::now();
    let mut grid = schedule(start);
    grid.index = 0;
    grid.period_ns = 100_000_000;
    let end = start + Duration::from_secs(1);
    let (tx, rx) = mpsc::sync_channel(1);
    let counters = Arc::new(Counters::default());
    let reg = Clock(tx, 0, counters.clone())
        .register_rate(grid, start, end, 10, |_| true)
        .unwrap();
    let (_, mut lane) = rx.try_recv().unwrap().unwrap();
    let at = start + Duration::from_millis(310);
    assert!(lane.drive(&counters, || at));
    assert_eq!(reg.sent(), 1);
    assert_eq!(
        counters.skipped.load(Ordering::Acquire),
        3,
        "missing stale slots"
    );
    assert_eq!(lane.eligible, start + Duration::from_millis(400));
    assert!(lane.drive(&counters, || at));
    assert!(!lane.drive(&counters, || end));
    assert_eq!(reg.complete(), 1);
    assert_eq!(counters.skipped.load(Ordering::Acquire), 9);
    assert_eq!(counters.expired.load(Ordering::Acquire), 6);
}

/// A lane sending `burst` datagrams per slot at 200 a second for `window`.
fn lane_at_200(
    start: Instant,
    burst: u64,
    window: Duration,
    counters: &Arc<Counters>,
    send: impl FnMut(u64) -> bool + Send + 'static,
) -> (Registration, Lane) {
    let mut grid = schedule(start);
    grid.index = 0;
    grid.period_ns = 5_000_000 * burst;
    grid.burst = burst;
    let (tx, rx) = mpsc::sync_channel(1);
    let reg = Clock(tx, 0, counters.clone())
        .register_rate(grid, start, start + window, 200, send)
        .unwrap();
    let (_, lane) = rx.try_recv().unwrap().unwrap();
    (reg, lane)
}

#[test]
fn a_group_goes_out_in_one_slot_and_the_window_total_is_exact() {
    let start = Instant::now();
    let counters = Arc::new(Counters::default());
    let (reg, mut lane) = lane_at_200(start, 12, Duration::from_secs(60), &counters, |_| true);
    assert_eq!(lock(&reg.0).outstanding, 12_000);
    for slot in 1..=1000 {
        let at = lane.eligible;
        assert_eq!(at, start + Duration::from_millis(60 * (slot - 1)));
        assert_eq!(lane.drive(&counters, || at), slot < 1000);
        assert_eq!(reg.sent(), 12 * slot, "sends per slot");
    }
    assert_eq!(reg.complete(), 12_000);
    assert_eq!(counters.datagrams_sent.load(Ordering::Relaxed), 12_000);
    assert_eq!(counters.skipped.load(Ordering::Relaxed), 0);
    assert_eq!(counters.late_sends.load(Ordering::Relaxed), 0);
}

#[test]
fn a_stall_skips_the_same_datagrams_grouped_or_not() {
    let window = Duration::from_secs(60);
    let run = |burst: u64, stall: Duration| {
        let start = Instant::now();
        let counters = Arc::new(Counters::default());
        let (reg, mut lane) = lane_at_200(start, burst, window, &counters, |_| true);
        let stalled = start + window / 2;
        let mut at_stall = 0;
        for _ in 0..12_000 {
            let due = lane.eligible;
            let late = due == stalled;
            let at = if late { due + stall } else { due };
            let more = lane.drive(&counters, || at);
            if late {
                at_stall = counters.skipped.load(Ordering::Relaxed);
            }
            if !more {
                break;
            }
        }
        let sent = reg.complete();
        let skipped = counters.skipped.load(Ordering::Relaxed);
        assert_eq!(sent + skipped, 12_000, "burst {burst} stall {stall:?}");
        (at_stall, skipped)
    };
    for (ms, stale) in [
        (1_000, 0),
        (1_300, 260),
        (2_000, 400),
        (5_000, 1_000),
        (10_000, 2_000),
    ] {
        let stall = Duration::from_millis(ms);
        let (one, twelve) = (run(1, stall), run(12, stall));
        assert_eq!(one, (stale, stale), "single stall {ms} ms");
        assert!(
            one.0.abs_diff(twelve.0) <= 12 && one.1.abs_diff(twelve.1) <= 12,
            "stall {ms} ms: single {one:?} grouped {twelve:?}"
        );
    }
}

#[test]
fn the_grouped_stale_cutoff_is_250_datagram_periods() {
    for (lag_ns, skipped) in [(1_250_000_000, 0), (1_250_000_001, 240)] {
        let start = Instant::now();
        let counters = Arc::new(Counters::default());
        let (reg, mut lane) = lane_at_200(start, 12, Duration::from_secs(60), &counters, |_| true);
        assert!(lane.drive(&counters, || start + Duration::from_nanos(lag_ns)));
        assert_eq!(reg.sent(), 12);
        assert_eq!(
            counters.skipped.load(Ordering::Relaxed),
            skipped,
            "grouped stale cutoff lag={lag_ns}"
        );
        assert_eq!(lane.schedule.index, 1 + skipped / 12);
    }
}

#[test]
fn a_failed_send_inside_a_group_uses_its_slot_but_not_its_sequence() {
    let start = Instant::now();
    let counters = Arc::new(Counters::default());
    let (tx, sequences) = mpsc::channel();
    let mut attempts = 0;
    let (reg, mut lane) = lane_at_200(
        start,
        12,
        Duration::from_millis(120),
        &counters,
        move |sequence| {
            attempts += 1;
            tx.send(sequence).unwrap();
            attempts != 5
        },
    );
    assert!(lane.drive(&counters, || start));
    assert_eq!(lock(&reg.0).outstanding, 12);
    assert_eq!(
        sequences.try_iter().collect::<Vec<_>>(),
        [0, 1, 2, 3, 4, 4, 5, 6, 7, 8, 9, 10]
    );
    let at = lane.eligible;
    assert!(!lane.drive(&counters, || at));
    assert_eq!(reg.complete(), 23);
    assert_eq!(counters.datagrams_err.load(Ordering::Relaxed), 1);
    assert_eq!(counters.skipped.load(Ordering::Relaxed), 0);
}

#[test]
fn cancelling_between_groups_charges_the_remaining_datagrams_once() {
    let start = Instant::now();
    let counters = Arc::new(Counters::default());
    let (reg, mut lane) = lane_at_200(start, 12, Duration::from_secs(3), &counters, |seq| {
        assert!(seq < 12, "cancelled lane submitted another group");
        true
    });
    assert!(lane.drive(&counters, || start));
    let next = lane.eligible;
    assert_eq!(reg.complete(), 12);
    assert!(!lane.drive(&counters, || next));
    assert_eq!(counters.datagrams_sent.load(Ordering::Relaxed), 12);
    assert_eq!(counters.skipped.load(Ordering::Relaxed), 588);
    assert_eq!(counters.expired.load(Ordering::Relaxed), 588);
}

#[test]
fn a_partial_window_ends_with_a_partial_group() {
    // 150 ms at 200/s is 30 datagrams: two whole groups and half of one.
    let window = Duration::from_millis(150);
    let start = Instant::now();
    let counters = Arc::new(Counters::default());
    let (reg, mut lane) = lane_at_200(start, 12, window, &counters, |_| true);
    for (sent, more) in [(12, true), (24, true), (30, false)] {
        let at = lane.eligible;
        assert_eq!(lane.drive(&counters, || at), more);
        assert_eq!(reg.sent(), sent);
    }
    assert_eq!(reg.complete(), 30);
    assert_eq!(counters.skipped.load(Ordering::Relaxed), 0);

    // A late lane skips whole slots, never more than what is left.
    for (late_ms, skipped, sent) in [(60, 12, 18), (110, 18, 12)] {
        let counters = Arc::new(Counters::default());
        let (reg, mut lane) = lane_at_200(start, 12, window, &counters, |_| true);
        let late = start + Duration::from_millis(late_ms);
        if lane.drive(&counters, || late) {
            let at = lane.eligible;
            assert!(!lane.drive(&counters, || at));
        }
        assert_eq!(reg.complete(), sent, "{late_ms} ms late");
        assert_eq!(counters.skipped.load(Ordering::Relaxed), skipped);
        assert_eq!(counters.expired.load(Ordering::Relaxed), 0);
    }
}
