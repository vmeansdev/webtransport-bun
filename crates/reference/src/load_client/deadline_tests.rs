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
fn late_send_skips_only_the_slot_that_cannot_fit_before_end() {
    let start = Instant::now();
    let reg = Registration::default();
    let counters = Counters::default();
    reg.0.lock().unwrap().outstanding = 5;
    let mut lane = Lane {
        schedule: schedule(start),
        eligible: schedule(start).deadline(),
        end: start + Duration::from_millis(6),
        state: reg.0.clone(),
        send: Box::new(|sequence| {
            assert!(sequence < 4);
            true
        }),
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
    assert_eq!(reg.complete(&counters), 4);
}

#[test]
fn failure_reuses_sequence_and_dropped_registration_prevents_more_sends() {
    let start = Instant::now();
    let reg = Registration::default();
    let counters = Counters::default();
    let mut retry = false;
    reg.0.lock().unwrap().outstanding = 5;
    let mut lane = Lane {
        schedule: schedule(start),
        eligible: schedule(start).deadline(),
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
#[test]
fn short_stalls_recover_gradually_with_no_early_or_extra_send() {
    let start = Instant::now();
    let reg = Registration::default();
    reg.0.lock().unwrap().outstanding = 20;
    let counters = Counters::default();
    let mut lane = Lane {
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
    assert_eq!(reg.complete(&counters), 20);
    assert_eq!(counters.skipped.load(Ordering::Relaxed), 0);
    assert_eq!(counters.max_lag_ns.load(Ordering::Relaxed), 2_000_000);
    assert_eq!(counters.late_sends.load(Ordering::Relaxed), 6);
}

#[test]
fn end_before_dispatch_accounts_for_every_pending_slot() {
    let (tx, rx) = mpsc::sync_channel(1);
    let start = Instant::now();
    let counters = Counters::default();
    let end = start + Duration::from_millis(6);
    let reg = Clock(tx, 0)
        .register(schedule(start), end, |_| true)
        .unwrap();
    let (_, mut lane) = rx.try_recv().unwrap().unwrap();
    assert!(lane.drive(&counters, || start + Duration::from_millis(1)));
    assert!(!lane.drive(&counters, || end));
    assert_eq!(reg.complete(&counters), 1);
    assert_eq!(counters.expired.load(Ordering::Relaxed), 4);
    assert_eq!(counters.skipped.load(Ordering::Relaxed), 4);
    assert_eq!(counters.datagrams_sent.load(Ordering::Relaxed), 1);
}

#[test]
fn completing_last_submission_at_cutoff_cannot_invent_an_extra_skip() {
    let (tx, rx) = mpsc::sync_channel(1);
    let start = Instant::now();
    let counters = Counters::default();
    let end = start + Duration::from_millis(2);
    let reg = Clock(tx, 0)
        .register(schedule(start), end, |_| true)
        .unwrap();
    let (_, mut lane) = rx.try_recv().unwrap().unwrap();
    let mut times = [start + Duration::from_micros(1500), end].into_iter();
    assert!(!lane.drive(&counters, || times.next().unwrap()));
    assert_eq!(reg.complete(&counters), 1);
    assert_eq!(counters.max_submit_ns.load(Ordering::Relaxed), 500_000);
    assert_eq!(counters.skipped.load(Ordering::Relaxed), 0);
}
