use super::*;
use std::sync::Arc;

#[test]
fn close_is_exclusive_with_admission_and_preserves_owned_releases() {
    let component = Arc::new(Component::new("reflector"));
    component.advance(1, 1).unwrap();
    let mutation = component.mutation().unwrap();
    assert!(component.try_exclusive().is_err());
    drop(mutation);
    let interval = component
        .start_at(IntervalKind::ReflectQueueWait, 100)
        .unwrap();
    let reservation = component
        .reserve(GaugeKind::ReflectReservedSlots, 1)
        .unwrap();
    let cut = component.try_exclusive().unwrap();
    assert!(!component.quiescent());
    drop(cut);
    interval.finish_at(1_100);
    drop(reservation);
    let cut = component.try_exclusive().unwrap();
    assert!(component.quiescent());
    cut.seal();
    assert!(
        component
            .start_at(IntervalKind::ReflectQueueWait, 2_000)
            .is_none()
    );
    assert!(
        component
            .reserve(GaugeKind::ReflectReservedSlots, 1)
            .is_none()
    );
    assert!(component.quiescent());
    assert_eq!(component.snapshot().errors, 2);
}

#[test]
fn late_component_reports_creation_phase_without_fabricated_earlier_cuts() {
    let component = Arc::new(Component::new_at("reflector", 2));
    let snap = component.snapshot();
    assert_eq!(snap.created_phase, "steady");
    assert_eq!(snap.phase, "steady");
    assert!(snap.cuts.is_empty());
    assert_eq!(snap.gauges.len(), 4);
    assert!(snap.gauges.iter().all(|entry| entry.gauge.phase == 2));
    component.advance(3, now_ns()).unwrap();
    let snap = component.snapshot();
    assert_eq!(snap.cuts.len(), 1);
    assert_eq!(snap.cuts[0].phase, "drain");
    assert!(
        component
            .start_at(IntervalKind::ReflectSendCall, 1)
            .is_some()
    );
}

#[test]
fn registry_close_is_atomic_across_components_and_terminal_clock_is_stable() {
    let first = Arc::new(Component::new_at("udp-socket", 4));
    let second = Arc::new(Component::new_at("reflector", 4));
    let mut registry = Registry {
        phase: 4,
        components: vec![first.clone(), second.clone()],
        ..Registry::default()
    };
    let outstanding = second.reserve(GaugeKind::ReflectReservedSlots, 1).unwrap();
    assert!(registry.close().is_err());
    assert!(!registry.closed());
    let first_still_open = first.start_at(IntervalKind::UdpQueueWait, 10).unwrap();
    first_still_open.finish_at(20);
    drop(outstanding);
    registry.close().unwrap();
    let frozen = registry.json(true).unwrap();
    registry.close().unwrap();
    assert_eq!(registry.json(true).unwrap(), frozen);
    assert!(first.mutation().is_none());
    assert!(second.mutation().is_none());
}

#[test]
fn origin_phase_keeps_queue_wait_separate_from_send_call_and_exposes_crossing() {
    let component = Arc::new(Component::new("reflector"));
    component.advance(1, 10).unwrap();
    let queued = component
        .start_at(IntervalKind::ReflectQueueWait, 100)
        .unwrap();
    component.advance(2, 1_000_000).unwrap();
    queued.finish_at(5_000_100);
    let send = component
        .start_at(IntervalKind::ReflectSendCall, 5_000_100)
        .unwrap();
    send.finish_at(5_001_100);
    let snap = component.snapshot();
    let queue_hist = &snap.phases[0].intervals[0].histogram;
    let send_hist = &snap.phases[1].intervals[1].histogram;
    assert_eq!(queue_hist.count, 1);
    assert_eq!(queue_hist.crossed_phase, 1);
    assert_eq!(queue_hist.buckets[13], 1); // 5 ms is in (4.096, 8.192] ms
    assert_eq!(send_hist.buckets[0], 1); // exactly 1 us, not the 5 ms queue wait
    assert!(component.quiescent());
}

#[test]
fn dropped_or_rejected_intervals_do_not_claim_completed_latency() {
    let component = Arc::new(Component::new("udp-socket"));
    component.advance(1, 1).unwrap();
    let waiting = component.start_at(IntervalKind::FlusherEagain, 10).unwrap();
    assert!(!component.quiescent());
    drop(waiting);
    component
        .start_at(IntervalKind::UdpQueueWait, 20)
        .unwrap()
        .reject();
    let snap = component.snapshot();
    assert_eq!(snap.phases[0].intervals[3].histogram.censored, 1);
    assert_eq!(snap.phases[0].intervals[4].histogram.rejected, 1);
    assert_eq!(snap.phases[0].intervals[3].histogram.count, 0);
    assert!(component.quiescent());
}

#[test]
fn reservation_releases_on_drop_and_carried_high_water_does_not_leak() {
    let component = Arc::new(Component::new("reflector"));
    component.advance(1, 1).unwrap();
    let guard = component
        .reserve(GaugeKind::ReflectReservedSlots, 3)
        .unwrap();
    component.advance(2, 2).unwrap();
    assert!(!component.quiescent());
    drop(guard);
    let snapshot = component.snapshot();
    assert_eq!(snapshot.gauges[0].gauge.current, 0);
    assert_eq!(snapshot.gauges[0].gauge.phase_high_water[2], 3);
    assert!(component.quiescent());
    assert!(component.advance(4, 4).is_err());
    assert!(component.advance(2, 3).is_ok());
    assert_eq!(component.snapshot().cuts.len(), 2);
}

#[test]
fn exclusive_nanosecond_buckets_cover_sub_microsecond_and_long_waits() {
    let histogram = PhaseHistogram::default();
    for ns in [0, 1, 1_000, 1_001, 8_000, 2_000_000_000] {
        histogram.observe(ns, false);
    }
    let snapshot = histogram.snapshot();
    assert_eq!(snapshot.count, 6);
    assert_eq!(snapshot.buckets.iter().sum::<u64>(), 6);
    assert_eq!(snapshot.buckets[0], 3);
    assert_eq!(snapshot.buckets[1], 1);
    assert_eq!(snapshot.buckets[3], 1);
    assert_eq!(snapshot.buckets[21], 1);
    assert_eq!(snapshot.crossed_phase, 0);
    assert_eq!(snapshot.overflow, 0);
}

#[test]
fn histogram_boundaries_are_inclusive_with_one_overflow_bucket() {
    for index in 0..31 {
        let upper = 1000_u64 << index;
        let bank = PhaseHistogram::default();
        bank.observe(upper, false);
        bank.observe(upper + 1, false);
        let snap = bank.snapshot();
        assert_eq!(snap.buckets.len(), 32);
        assert_eq!(snap.buckets[index], 1);
        assert_eq!(snap.buckets[index + 1], 1);
        assert_eq!(snap.count, 2);
        assert_eq!(snap.overflow, u64::from(index == 30));
    }
}

#[test]
fn crossing_and_censored_intervals_are_not_zero_duration_completions() {
    let bank = PhaseHistogram::default();
    bank.started();
    bank.started();
    bank.completed(5_000_000, true);
    let snapshot = bank.snapshot();
    assert_eq!(snapshot.count, 1);
    assert_eq!(snapshot.crossed_phase, 1);
    assert_eq!(snapshot.outstanding, 1);
    assert_eq!(snapshot.buckets.iter().sum::<u64>(), 1);
}

#[test]
fn high_water_cut_carries_existing_ownership_without_reset_races() {
    let gauge = PhaseGauge::default();
    gauge.advance(1).unwrap();
    gauge.change(7).unwrap();
    gauge.change(-2).unwrap();
    gauge.advance(2).unwrap();
    gauge.change(-4).unwrap();
    let snapshot = gauge.snapshot();
    assert_eq!(snapshot.current, 1);
    assert_eq!(snapshot.phase_high_water[1], 7);
    assert_eq!(snapshot.phase_high_water[2], 5);
    gauge.change(8).unwrap();
    gauge.advance(3).unwrap();
    let snapshot = gauge.snapshot();
    assert_eq!(snapshot.phase_high_water[2], 9);
    assert_eq!(snapshot.phase_high_water[3], 9);
}

#[test]
fn gauge_rejects_underflow_overflow_and_invalid_phase_without_mutation() {
    let gauge = PhaseGauge::default();
    assert!(gauge.change(-1).is_err());
    assert!(gauge.change(1_i64 << 30).is_err());
    assert!(gauge.advance(2).is_err());
    gauge.advance(1).unwrap();
    gauge.advance(1).unwrap();
    assert!(gauge.advance(0).is_err());
    assert!(gauge.advance(9).is_err());
    let snap = gauge.snapshot();
    assert_eq!(snap.current, 0);
    assert_eq!(snap.phase, 1);
    assert_eq!(snap.phase_high_water, [0; 5]);
}

#[test]
fn concurrent_updates_and_phase_cuts_preserve_count_and_high_water() {
    let gauge = Arc::new(PhaseGauge::default());
    gauge.advance(1).unwrap();
    let mut threads = Vec::new();
    let (held_tx, held_rx) = std::sync::mpsc::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel();
    let held = Arc::clone(&gauge);
    let deadline = std::time::Duration::from_secs(5);
    threads.push(std::thread::spawn(move || {
        held.change(1).unwrap();
        held_tx.send(()).unwrap();
        release_rx.recv_timeout(deadline).unwrap();
        held.change(-1).unwrap();
    }));
    held_rx.recv_timeout(deadline).unwrap();
    for _ in 0..3 {
        let gauge = Arc::clone(&gauge);
        threads.push(std::thread::spawn(move || {
            for _ in 0..10_000 {
                gauge.change(1).unwrap();
                gauge.change(-1).unwrap();
            }
        }));
    }
    gauge.advance(2).unwrap();
    gauge.advance(3).unwrap();
    gauge.advance(4).unwrap();
    release_tx.send(()).unwrap();
    for thread in threads {
        thread.join().unwrap();
    }
    let snapshot = gauge.snapshot();
    assert_eq!(snapshot.current, 0);
    assert!(snapshot.phase_high_water.iter().all(|&value| value <= 4));
    assert!(
        snapshot.phase_high_water[1..]
            .iter()
            .all(|&value| value > 0)
    );
}

#[test]
fn diagnostic_registry_controls_order_capacity_and_terminal_state() {
    let Ok(flag) = std::env::var("WT_TEST_DIAGNOSTIC_CHILD") else {
        for enabled in [false, true] {
            crate::test_support::diagnostic_child(enabled);
        }
        return;
    };
    let active = flag == "1";
    let snapshot =
        |phase| serde_json::from_str::<serde_json::Value>(&control(phase).unwrap()).unwrap();
    assert_eq!(snapshot(None)["enabled"], active);
    assert!(control(Some("unknown")).is_err());
    if !active {
        assert!(register("reflector").is_none());
        assert_eq!(snapshot(Some("connect"))["phase"], "unarmed");
        return;
    }
    let first = register("reflector").unwrap();
    assert!(control(Some("steady")).is_err());
    assert_eq!(snapshot(Some("connect"))["phase"], "connect");
    let held = first.mutation().unwrap();
    assert_eq!(snapshot(Some("connect"))["phase"], "connect");
    drop(held);
    for phase in ["steady", "drain", "idle"] {
        assert_eq!(snapshot(Some(phase))["phase"], phase);
    }
    assert!(control(Some("connect")).is_err());
    for _ in 1..64 {
        assert!(register("reflector").is_some());
    }
    assert!(register("reflector").is_none());
    assert_eq!(snapshot(None)["errors"], 1);
    assert_eq!(snapshot(Some("closed"))["finalized"], true);
    assert!(control(Some("idle")).is_err());
    assert!(register("reflector").is_none());
}

#[test]
fn finalized_registry_refuses_registration_even_below_capacity() {
    if std::env::var_os("WT_TEST_DIAGNOSTIC_CHILD").is_none() {
        crate::test_support::diagnostic_child(true);
        return;
    }
    assert!(register("reflector").is_some());
    for name in ["connect", "steady", "drain", "idle", "closed"] {
        control(Some(name)).expect("phase transition");
    }
    assert!(register("reflector").is_none());
}

#[test]
fn poisoned_diagnostic_locks_are_recovered_instead_of_panicking() {
    if std::env::var_os("WT_TEST_DIAGNOSTIC_CHILD").is_none() {
        crate::test_support::diagnostic_child(true);
        return;
    }
    let component = register("reflector").expect("first registration");
    let held = Arc::clone(&component);
    let cuts = std::thread::spawn(move || {
        let _cuts = held.cuts.lock().unwrap();
        panic!("poison the diagnostic cuts");
    });
    assert!(cuts.join().is_err());
    let registry_lock = std::thread::spawn(|| {
        let _registry = registry().lock().unwrap();
        panic!("poison the diagnostic registry");
    });
    assert!(registry_lock.join().is_err());
    assert!(component.cuts.is_poisoned() && registry().is_poisoned());

    assert!(register("reflector").is_some(), "register after poison");
    let cut: serde_json::Value =
        serde_json::from_str(&control(Some("connect")).expect("a phase cut after poison")).unwrap();
    assert_eq!(cut["phase"], "connect");
    assert_eq!(cut["components"].as_array().unwrap().len(), 2);
    assert_eq!(cut["components"][0]["cuts"][0]["phase"], "connect");
    let read: serde_json::Value =
        serde_json::from_str(&control(None).expect("a snapshot after poison")).unwrap();
    assert_eq!(read["phase"], "connect");
}
