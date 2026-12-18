fn parse_report(raw: &str) -> serde_json::Value {
    serde_json::from_str(raw).expect("well-formed JSON report")
}

#[derive(Debug, Eq, PartialEq)]
struct ScheduleAccounting {
    due: u64,
    fired: u64,
    skipped: u64,
    unpresented: u64,
}

fn reported_schedule(raw: &str) -> (ScheduleAccounting, bool) {
    let report = parse_report(raw);
    (
        ScheduleAccounting {
            due: report["scheduleTicksDue"].as_u64().unwrap(),
            fired: report["scheduleTicksFired"].as_u64().unwrap(),
            skipped: report["scheduleTicksSkipped"].as_u64().unwrap(),
            unpresented: report["scheduleTicksUnpresented"].as_u64().unwrap(),
        },
        report["scheduleTicksReconciled"].as_bool().unwrap(),
    )
}

fn schedule_accounting(
    elapsed: Duration,
    interval: Duration,
    phase_offset: f64,
    fired: u64,
    skipped: u64,
    processed: u64,
    capacity: Option<u64>,
) -> (ScheduleAccounting, bool) {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .start_paused(true)
        .build()
        .unwrap();
    rt.block_on(async {
        let options = Options {
            send_interval: interval,
            ..Options::defaults()
        };
        let shared = Shared::new(1);
        let mut active = None;
        sync_send_window(
            &shared,
            None,
            true,
            &mut active,
            Some(SendWindowKind::Steady),
            &options,
            phase_offset,
            false,
            tokio::time::Instant::now(),
        );
        let window = active.as_mut().unwrap();
        window.processed = processed;
        window.capacity = capacity;
        shared
            .steady
            .counters
            .ticks_fired
            .store(fired, Ordering::Relaxed);
        shared
            .steady
            .counters
            .ticks_skipped
            .store(skipped, Ordering::Relaxed);
        tokio::time::advance(elapsed).await;
        sync_send_window(
            &shared,
            None,
            true,
            &mut active,
            None,
            &options,
            phase_offset,
            false,
            tokio::time::Instant::now(),
        );
        reported_schedule(&shared.steady.to_json())
    })
}

use crate::g6_protocol::{
    TickObservation, class_for_tick, first_tick_offset, observe_tick, ticks_due_after,
};
use crate::g6_sharding::DcidPlan;
use crate::latency_probe::{
    CLASS_ACK, CLASS_SNAPSHOT, STAMP_BYTES_V3, monotonic_ns, write_stamp_v3,
};
use std::fs;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::Path;
use std::sync::atomic::Ordering;
use std::time::Duration;

#[test]
fn datagram_driver_json_reports_mode_and_pump_counts() {
    let pump = wtransport::DatagramDriverStats {
        pump: true,
        pumps_spawned: 7,
        pumps_live: 3,
    };
    assert_eq!(
        super::datagram_driver_json(pump),
        r#"{"mode":"pump","pumpsSpawned":7,"pumpsLive":3}"#
    );
    let legacy = wtransport::DatagramDriverStats {
        pump: false,
        pumps_spawned: 0,
        pumps_live: 0,
    };
    assert_eq!(
        super::datagram_driver_json(legacy),
        r#"{"mode":"legacy","pumpsSpawned":0,"pumpsLive":0}"#
    );
}

use super::*;
use crate::latency_probe::{CLASS_ACTION, CLASS_MOVE};

#[test]
fn ticks_due_is_stable_across_the_window_edge() {
    // The half-interval offset puts the boundary in the middle of a slot, so
    // a snapshot taken slightly early or late books the same count.
    let interval = Duration::from_millis(250);
    for skew_ms in [-100i64, -1, 0, 1, 100] {
        let elapsed = Duration::from_millis((120_000 + skew_ms) as u64);
        assert_eq!(
            ticks_due_after(elapsed, interval, 0.0),
            480,
            "skew {skew_ms}"
        );
    }
}

#[test]
fn the_registered_upstream_rate_is_what_the_schedule_produces() {
    // 4 pps over a 120 s window, which is the §1.2 figure.
    let due = ticks_due_after(Duration::from_secs(120), Duration::from_millis(250), 0.0);
    assert_eq!(due, 480);
    assert_eq!(due as f64 / 120.0, 4.0);
}

#[test]
fn stagger_spreads_first_ticks_over_one_interval() {
    let interval = Duration::from_millis(250);
    assert_eq!(first_tick_offset(interval, 0.0), Duration::from_millis(125));
    assert_eq!(first_tick_offset(interval, 0.5), Duration::from_millis(250));
    // Fractions outside [0,1] cannot pull a tick before the window.
    assert_eq!(
        first_tick_offset(interval, -1.0),
        Duration::from_millis(125)
    );
    assert_eq!(first_tick_offset(interval, 9.0), Duration::from_millis(375));
}

#[test]
fn every_eighth_tick_is_an_action() {
    // 4 pps movement, one action every 8 ticks = the registered 0.5 pps.
    let actions = (1..=800u64)
        .filter(|s| class_for_tick(*s, 8) == CLASS_ACTION)
        .count();
    assert_eq!(actions, 100);
    assert_eq!(class_for_tick(8, 8), CLASS_ACTION);
    assert_eq!(class_for_tick(9, 8), CLASS_MOVE);
    // Zero disables actions rather than making every tick one.
    assert_eq!(class_for_tick(8, 0), CLASS_MOVE);
}

#[test]
fn shared_protocol_cadence_matches_the_client_schedule() {
    assert_eq!(g6_protocol::action_every_nth_tick(), 8);
    let shared_actions = (1..=800u64)
        .filter(|s| {
            g6_protocol::class_for_tick(*s, g6_protocol::action_every_nth_tick()) == CLASS_ACTION
        })
        .count();
    assert_eq!(shared_actions, 100);
}

#[test]
fn the_severed_cohort_is_decided_before_the_run() {
    assert!(is_severed(0, 1000));
    assert!(is_severed(999, 1000));
    assert!(!is_severed(1000, 1000));
    // A cohort of zero severs nobody: the storm arm is off.
    assert!(!is_severed(0, 0));
}

#[test]
fn observe_tick_reports_nonnegative_lag_without_future_deadlines() {
    let interval = Duration::from_millis(250);
    let scheduled = tokio::time::Instant::now();

    let exact = observe_tick(scheduled, scheduled, 1_000_000_000, interval);
    assert_eq!(
        exact,
        TickObservation {
            intended_ns: 1_000_000_000,
            lag_ns: 0,
            skipped_ticks: 0,
        }
    );

    let late_3ms = observe_tick(
        scheduled,
        scheduled + Duration::from_millis(3),
        1_003_000_000,
        interval,
    );
    assert_eq!(late_3ms.lag_ns, 3_000_000);
    assert_eq!(late_3ms.intended_ns, 1_000_000_000);
    assert_eq!(late_3ms.skipped_ticks, 0);

    let half_plus = observe_tick(
        scheduled,
        scheduled + Duration::from_millis(126),
        2_126_000_000,
        interval,
    );
    assert_eq!(half_plus.lag_ns, 126_000_000);
    assert_eq!(half_plus.intended_ns, 2_000_000_000);
    assert_eq!(half_plus.skipped_ticks, 0);

    let two_exact = observe_tick(
        scheduled,
        scheduled + Duration::from_millis(500),
        3_500_000_000,
        interval,
    );
    assert_eq!(two_exact.lag_ns, 500_000_000);
    assert_eq!(two_exact.intended_ns, 3_000_000_000);
    assert_eq!(two_exact.skipped_ticks, 2);

    let two_plus = observe_tick(
        scheduled,
        scheduled + Duration::from_millis(503),
        4_503_000_000,
        interval,
    );
    assert_eq!(two_plus.lag_ns, 503_000_000);
    assert_eq!(two_plus.intended_ns, 4_000_000_000);
    assert_eq!(two_plus.skipped_ticks, 2);

    let saturated = observe_tick(
        scheduled,
        scheduled + Duration::from_secs(1),
        400_000_000,
        interval,
    );
    assert_eq!(saturated.lag_ns, 1_000_000_000);
    assert_eq!(saturated.intended_ns, 0);
    assert_eq!(saturated.skipped_ticks, 4);
}

#[test]
fn schedule_accounting_respects_phase_offset_and_reconciles() {
    let interval = Duration::from_millis(250);
    let (aligned, reconciled) =
        schedule_accounting(Duration::from_millis(600), interval, 0.0, 2, 0, 2, None);
    assert_eq!(
        aligned,
        ScheduleAccounting {
            due: 2,
            fired: 2,
            skipped: 0,
            unpresented: 0,
        }
    );
    assert!(reconciled);

    let (offset, reconciled) =
        schedule_accounting(Duration::from_millis(600), interval, 1.0, 1, 0, 1, None);
    assert_eq!(
        offset,
        ScheduleAccounting {
            due: 1,
            fired: 1,
            skipped: 0,
            unpresented: 0,
        }
    );
    assert!(reconciled);

    let (skipped, reconciled) =
        schedule_accounting(Duration::from_millis(875), interval, 1.0, 2, 1, 3, None);
    assert_eq!(
        skipped,
        ScheduleAccounting {
            due: 3,
            fired: 2,
            skipped: 1,
            unpresented: 0,
        }
    );
    assert!(reconciled);
}

#[test]
fn schedule_accounting_measures_the_window_close_boundary_as_unpresented() {
    let interval = Duration::from_millis(250);
    // The wall clock made three ticks due but the session's loop only
    // processed two before the window closed: the remainder is measured
    // as unpresented and the ledger still reconciles exactly.
    let (boundary, reconciled) =
        schedule_accounting(Duration::from_millis(800), interval, 0.0, 2, 0, 2, None);
    assert_eq!(
        boundary,
        ScheduleAccounting {
            due: 3,
            fired: 2,
            skipped: 0,
            unpresented: 1,
        }
    );
    assert!(reconciled);
}

#[test]
fn schedule_accounting_caps_due_at_the_registered_capacity() {
    let interval = Duration::from_millis(250);
    // The drain flip was observed late — the wall clock says 4 ticks —
    // but the registered window only demanded 3; the offer is the
    // registered demand, not the stretched wall clock.
    let (capped, reconciled) = schedule_accounting(
        Duration::from_millis(1_100),
        interval,
        0.0,
        3,
        0,
        3,
        Some(3),
    );
    assert_eq!(
        capped,
        ScheduleAccounting {
            due: 3,
            fired: 3,
            skipped: 0,
            unpresented: 0,
        }
    );
    assert!(reconciled);

    // A session that died early is charged only for what its schedule
    // reached, still under the cap.
    let (early, reconciled) =
        schedule_accounting(Duration::from_millis(600), interval, 0.0, 1, 0, 1, Some(3));
    assert_eq!(early.due, 2);
    assert_eq!(early.unpresented, 1);
    assert!(reconciled);
}

#[test]
fn schedule_accounting_refuses_to_reconcile_an_overfired_ledger() {
    let interval = Duration::from_millis(250);
    // More ticks processed than the registered demand allows: the
    // unpresented remainder saturates at zero rather than going negative,
    // and the ledger must NOT reconcile — that imbalance is a real
    // accounting defect, not a boundary artifact.
    let (overfired, reconciled) = schedule_accounting(
        Duration::from_millis(1_100),
        interval,
        0.0,
        5,
        0,
        5,
        Some(3),
    );
    assert_eq!(overfired.due, 3);
    assert_eq!(overfired.unpresented, 0);
    assert!(!reconciled);
}

#[test]
fn reconnect_failure_books_schedule_before_returning() {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(async {
        let shared = Shared::new(1);
        shared
            .lifetime
            .counters
            .ticks_fired
            .store(3, Ordering::Relaxed);
        shared
            .lifetime
            .counters
            .ticks_skipped
            .store(1, Ordering::Relaxed);
        let mut active_window = Some(ActiveSendWindow {
            kind: SendWindowKind::Storm,
            started_at: tokio::time::Instant::now() - Duration::from_millis(3600),
            ticker: tokio::time::interval(Duration::from_secs(1)),
            processed: 4,
            capacity: None,
        });
        let options = Options {
            send_interval: Duration::from_secs(1),
            ..Options::defaults()
        };

        record_reconnect_failure(
            &shared,
            None,
            true,
            &mut active_window,
            &options,
            0.0,
            false,
            "storm reconnect failed".to_string(),
        );

        assert!(active_window.is_none());
        assert_eq!(shared.sessions.reconnect_err.load(Ordering::Relaxed), 1);
        assert_eq!(
            shared.errors.lock().unwrap().as_slice(),
            ["storm reconnect failed"]
        );
        let accounting = ScheduleAccounting {
            due: shared.lifetime.counters.ticks_due.load(Ordering::Relaxed),
            fired: shared.lifetime.counters.ticks_fired.load(Ordering::Relaxed),
            skipped: shared
                .lifetime
                .counters
                .ticks_skipped
                .load(Ordering::Relaxed),
            unpresented: shared
                .lifetime
                .counters
                .ticks_unpresented
                .load(Ordering::Relaxed),
        };
        assert_eq!(
            accounting,
            ScheduleAccounting {
                due: 4,
                fired: 3,
                skipped: 1,
                unpresented: 0,
            }
        );
        assert!(reported_schedule(&shared.lifetime.to_json()).1);
    });
}

#[test]
fn parsing_keeps_the_validated_active_sessions_endpoints_and_barrier() {
    let args = |list: &[&str]| list.iter().map(|arg| arg.to_string()).collect::<Vec<_>>();
    let parsed = parse_args_from(
        args(&[
            "--sessions",
            "10",
            "--active-sessions",
            "4",
            "--endpoints",
            "3",
        ])
        .into_iter(),
    )
    .expect("valid options");
    assert_eq!(
        parsed.driving_sessions, 4,
        "the validated active session count"
    );
    assert_eq!(
        parsed.endpoint_config,
        validate_endpoint_configuration(3, false, None, None).unwrap()
    );
    assert!(parsed.phase_barrier.is_none());
    let every = parse_args_from(args(&["--sessions", "10"]).into_iter()).expect("valid");
    assert_eq!(
        every.driving_sessions, 10,
        "every session drives by default"
    );
    let barrier = parse_args_from(
        args(&[
            "--phase-barrier-id",
            "scan-1",
            "--phase-barrier-dir",
            "/nonexistent",
            "--phase-barrier-parties",
            "2",
        ])
        .into_iter(),
    )
    .expect("a valid barrier set");
    let barrier = barrier
        .phase_barrier
        .expect("the validated barrier is kept");
    let shown = format!("{barrier:?}");
    assert!(shown.contains("party: \"realm\""), "{shown}");
}

#[test]
fn active_workload_sessions_must_fit_inside_requested_realm() {
    assert_eq!(
        validate_active_workload_sessions(20_000, Some(10_000)).unwrap(),
        10_000
    );
    assert_eq!(
        validate_active_workload_sessions(20_000, None).unwrap(),
        20_000
    );
    assert!(validate_active_workload_sessions(20_000, Some(0)).is_err());
    assert!(validate_active_workload_sessions(20_000, Some(20_001)).is_err());
}

#[test]
fn only_the_registered_prefix_drives_companion_workload() {
    assert!(session_drives_workload(0, 10_000));
    assert!(session_drives_workload(9_999, 10_000));
    assert!(!session_drives_workload(10_000, 10_000));
    assert!(!session_drives_workload(19_999, 10_000));
}

#[test]
fn preregistration_sha256_is_required() {
    let err = validate_pre_registration_sha256(None).unwrap_err();
    assert_eq!(
        err.to_string(),
        "mmo-client: --preregistration-sha256 is required for mmo-client/2 reports"
    );
}

#[test]
fn preregistration_sha256_rejects_malformed_values() {
    for raw in [
        "",
        "abc",
        "zzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzz",
        "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdeg",
    ] {
        let err = validate_pre_registration_sha256(Some(raw)).unwrap_err();
        assert_eq!(
            err.to_string(),
            format!("mmo-client: --preregistration-sha256 must be 64 hex chars, got '{raw}'")
        );
    }
}

#[test]
fn preregistration_sha256_accepts_valid_and_is_json_safe() {
    let sha = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
    let parsed = validate_pre_registration_sha256(Some(sha)).unwrap();
    assert_eq!(parsed, sha);
    assert_eq!(json_string(Some(parsed.as_str())), format!("\"{sha}\""));
}

#[test]
fn started_at_is_required() {
    let err = validate_started_at(None).unwrap_err();
    assert_eq!(
        err.to_string(),
        "mmo-client: --started-at is required for mmo-client/2 reports"
    );
}

#[test]
fn started_at_rejects_malformed_values() {
    for raw in [
        "",
        "2026-08-24",
        "2026-08-24T08:00:00",
        "2026-08-24 08:00:00Z",
        "2026-08-24T08:00Z",
        "2026-08-24T08:00:00+00:00",
        "2026-99-24T08:00:00Z",
        "2026-02-30T08:00:00Z",
        "2025-02-29T08:00:00Z",
        "2026-08-24T24:00:00Z",
        "2026-08-24T08:60:00Z",
        "2026-08-24T08:00:60Z",
        "not-a-date",
    ] {
        let err = validate_started_at(Some(raw)).unwrap_err();
        assert_eq!(
            err.to_string(),
            format!("mmo-client: --started-at must be an RFC3339 UTC timestamp, got '{raw}'")
        );
    }
}

#[test]
fn started_at_accepts_valid_and_is_json_safe() {
    for raw in ["2026-08-24T08:00:00Z", "2026-08-24T08:00:00.123Z"] {
        let parsed = validate_started_at(Some(raw)).unwrap();
        assert_eq!(parsed, raw);
        assert_eq!(json_string(Some(parsed.as_str())), format!("\"{raw}\""));
    }
}

/// The classification the round trip depends on, exercised without a
/// network: an ack the server forgot to reflect must be *counted*, never
/// recorded as a round trip measured from the epoch.
#[test]
fn an_unreflected_ack_is_counted_and_not_measured() {
    let shared = Shared::new(1);
    let mut buf = [0u8; STAMP_BYTES_V3];
    write_stamp_v3(&mut buf, 0, 0, 1, CLASS_ACK);
    record_arrival(&buf, monotonic_ns(), false, PHASE_STEADY, &shared, None);
    assert_eq!(shared.lifetime.counters.rx_ack.load(Ordering::Relaxed), 1);
    assert_eq!(
        shared
            .lifetime
            .counters
            .ack_unreflected
            .load(Ordering::Relaxed),
        1
    );
    assert_eq!(parse_report(&shared.steady_drain.rtt.to_json())["count"], 0);
}

#[test]
fn a_reflected_ack_produces_exactly_one_round_trip_sample() {
    let shared = Shared::new(1);
    let sent_ns = monotonic_ns();
    let mut buf = [0u8; STAMP_BYTES_V3];
    write_stamp_v3(&mut buf, 0, 0, 1, CLASS_ACK);
    // The server's half: reflect the client's instant and report its dwell.
    buf[28..36].copy_from_slice(&sent_ns.to_le_bytes());
    buf[36..44].copy_from_slice(&3_000_000u64.to_le_bytes());
    record_arrival(
        &buf,
        sent_ns + 12_000_000,
        false,
        PHASE_STEADY,
        &shared,
        None,
    );
    let json = shared.steady_drain.rtt.to_json();
    assert_eq!(parse_report(&json)["count"], 1);
    assert_eq!(parse_report(&json)["negative"], 0);
    assert_eq!(
        parse_report(&shared.steady_drain.server_hold.to_json())["count"],
        1
    );
    assert_eq!(
        shared
            .lifetime
            .counters
            .ack_unreflected
            .load(Ordering::Relaxed),
        0
    );
}

/// §5.3: the survivor clause is computed over the survivor cohort alone.
/// A severed session's arrivals must not reach the survivor histogram, and a
/// survivor's must not reach it outside the storm window.
#[test]
fn survivor_accounting_excludes_the_severed_cohort() {
    let shared = Shared::new(1);
    let sent_ns = monotonic_ns();
    let mut buf = [0u8; STAMP_BYTES_V3];
    write_stamp_v3(&mut buf, 0, 0, 1, CLASS_ACK);
    buf[28..36].copy_from_slice(&sent_ns.to_le_bytes());

    record_arrival(&buf, sent_ns + 1_000_000, true, PHASE_STORM, &shared, None);
    assert_eq!(
        parse_report(&shared.storm_survivors.rtt.to_json())["count"],
        0
    );
    assert_eq!(
        shared
            .storm_survivors
            .counters
            .rx_ack
            .load(Ordering::Relaxed),
        0
    );

    record_arrival(&buf, sent_ns + 1_000_000, false, PHASE_STORM, &shared, None);
    assert_eq!(
        parse_report(&shared.storm_survivors.rtt.to_json())["count"],
        1
    );
    assert_eq!(
        shared
            .storm_survivors
            .counters
            .rx_ack
            .load(Ordering::Relaxed),
        1
    );

    // Outside the storm window a survivor's ack belongs to the steady
    // histogram, not the survivor one.
    record_arrival(
        &buf,
        sent_ns + 1_000_000,
        false,
        PHASE_STEADY,
        &shared,
        None,
    );
    assert_eq!(
        parse_report(&shared.storm_survivors.rtt.to_json())["count"],
        1
    );
    assert_eq!(parse_report(&shared.steady_drain.rtt.to_json())["count"], 1);
}

#[test]
fn survivor_loss_accounting_excludes_expected_severed_disconnects() {
    let shared = Shared::new(2);

    record_session_loss(PHASE_STORM, true, &shared, None);
    assert_eq!(shared.sessions.lost.load(Ordering::Relaxed), 0);
    assert_eq!(
        shared
            .storm_survivors
            .counters
            .sessions_lost
            .load(Ordering::Relaxed),
        0
    );

    record_session_loss(PHASE_STORM, false, &shared, None);
    assert_eq!(shared.sessions.lost.load(Ordering::Relaxed), 1);
    assert_eq!(
        shared
            .storm_survivors
            .counters
            .sessions_lost
            .load(Ordering::Relaxed),
        1
    );
    assert_eq!(
        parse_report(&shared.storm_survivors.to_json())["sessionsLost"],
        1
    );
}

#[test]
fn a_snapshot_is_counted_but_never_timed() {
    // Snapshots are interpolated client-side; the gate's latency clause is
    // on the ack class alone, and mixing them would measure tick wait.
    let shared = Shared::new(1);
    let mut buf = [0u8; STAMP_BYTES_V3];
    write_stamp_v3(&mut buf, 0, monotonic_ns(), 1, CLASS_SNAPSHOT);
    record_arrival(&buf, monotonic_ns(), false, PHASE_STEADY, &shared, None);
    assert_eq!(
        shared.lifetime.counters.rx_snapshot.load(Ordering::Relaxed),
        1
    );
    assert_eq!(parse_report(&shared.steady_drain.rtt.to_json())["count"], 0);
}

#[test]
fn drain_phase_keeps_receive_accounting_in_steady_drain_window() {
    let shared = Shared::new(1);
    let sent_ns = monotonic_ns();
    let mut buf = [0u8; STAMP_BYTES_V3];
    write_stamp_v3(&mut buf, 0, 0, 1, CLASS_ACK);
    buf[28..36].copy_from_slice(&sent_ns.to_le_bytes());
    buf[36..44].copy_from_slice(&2_000_000u64.to_le_bytes());

    record_arrival(&buf, sent_ns + 9_000_000, false, PHASE_DRAIN, &shared, None);

    assert_eq!(
        shared.steady_drain.counters.rx_ack.load(Ordering::Relaxed),
        1
    );
    assert_eq!(
        shared
            .steady_drain
            .counters
            .ack_unreflected
            .load(Ordering::Relaxed),
        0
    );
    assert_eq!(parse_report(&shared.steady_drain.rtt.to_json())["count"], 1);
    assert_eq!(parse_report(&shared.steady.rtt.to_json())["count"], 0);
    assert_eq!(
        shared
            .storm_survivors
            .counters
            .rx_ack
            .load(Ordering::Relaxed),
        0
    );
}

#[tokio::test(start_paused = true)]
async fn schedule_windows_reanchor_after_drain() {
    let shared = Shared::new(1);
    let options = Options {
        send_interval: Duration::from_millis(250),
        steady: Duration::from_secs(10),
        storm_window: Duration::from_secs(10),
        ..Options::defaults()
    };
    let mut active = None;
    let transition = |active: &mut Option<ActiveSendWindow>, desired| {
        sync_send_window(
            &shared,
            None,
            true,
            active,
            desired,
            &options,
            0.0,
            false,
            tokio::time::Instant::now(),
        );
    };
    transition(&mut active, Some(SendWindowKind::Steady));
    active.as_mut().unwrap().processed = 2;
    shared
        .steady
        .counters
        .ticks_fired
        .store(2, Ordering::Relaxed);
    tokio::time::advance(Duration::from_millis(600)).await;
    transition(&mut active, None);
    tokio::time::advance(Duration::from_secs(1)).await;
    let anchor = tokio::time::Instant::now();
    transition(&mut active, Some(SendWindowKind::Storm));
    let storm_window = active.as_mut().unwrap();
    assert_eq!(storm_window.started_at, anchor);
    assert_eq!(storm_window.processed, 0);
    storm_window.processed = 2;
    shared
        .storm_survivors
        .counters
        .ticks_fired
        .store(1, Ordering::Relaxed);
    shared
        .storm_survivors
        .counters
        .ticks_skipped
        .store(1, Ordering::Relaxed);
    tokio::time::advance(Duration::from_millis(375)).await;
    transition(&mut active, None);
    let (steady, steady_reconciled) = reported_schedule(&shared.steady.to_json());
    let (storm, storm_reconciled) = reported_schedule(&shared.storm_survivors.to_json());
    assert_eq!(
        steady,
        ScheduleAccounting {
            due: 2,
            fired: 2,
            skipped: 0,
            unpresented: 0,
        }
    );
    assert_eq!(
        storm,
        ScheduleAccounting {
            due: 2,
            fired: 1,
            skipped: 1,
            unpresented: 0,
        }
    );
    assert!(steady_reconciled);
    assert!(storm_reconciled);
}

#[test]
fn a_foreign_payload_is_counted_as_unstamped() {
    let shared = Shared::new(1);
    record_arrival(
        &[0u8; 64],
        monotonic_ns(),
        false,
        PHASE_STEADY,
        &shared,
        None,
    );
    assert_eq!(
        shared
            .lifetime
            .counters
            .rx_unstamped
            .load(Ordering::Relaxed),
        1
    );
    assert_eq!(shared.lifetime.counters.rx_other.load(Ordering::Relaxed), 0);
}

#[test]
fn roles_parse_and_round_trip() {
    assert_eq!(Role::parse("realm"), Some(Role::Realm));
    assert_eq!(Role::parse("publisher"), Some(Role::Publisher));
    assert_eq!(Role::parse("raid-subscriber"), Some(Role::RaidSubscriber));
    assert_eq!(Role::parse("raid"), Some(Role::RaidSubscriber));
    assert_eq!(Role::Publisher.as_str(), "publisher");
    assert_eq!(Role::RaidSubscriber.as_str(), "raid-subscriber");
    assert_eq!(Role::parse("nope"), None);
    assert_eq!(Role::Realm.as_str(), "realm");
}

#[test]
fn json_helpers_emit_null_for_missing_values() {
    assert_eq!(json_num(None), "null");
    assert_eq!(json_num(Some(f64::NAN)), "null");
    assert_eq!(json_u64(None), "null");
    assert_eq!(escape("a\"b\\c\nd"), "a\\\"b\\\\c d");
}

#[test]
fn host_udp_parser_selects_only_the_six_diagnostic_counters() {
    let fixture = concat!(
        "Udp: InDatagrams NoPorts InErrors OutDatagrams RcvbufErrors SndbufErrors IgnoredMulti\n",
        "Udp: 11 12 13 14 15 16 999\n",
    );

    assert_eq!(
        parse_host_udp_counters(fixture),
        Some(HostUdpCounters {
            in_datagrams: 11,
            no_ports: 12,
            in_errors: 13,
            out_datagrams: 14,
            rcvbuf_errors: 15,
            sndbuf_errors: 16,
        })
    );
}

#[test]
fn host_udp_parser_rejects_missing_or_malformed_selected_fields() {
    let missing = concat!(
        "Udp: InDatagrams NoPorts InErrors OutDatagrams RcvbufErrors\n",
        "Udp: 11 12 13 14 15\n",
    );
    let malformed = concat!(
        "Udp: InDatagrams NoPorts InErrors OutDatagrams RcvbufErrors SndbufErrors\n",
        "Udp: 11 12 nope 14 15 16\n",
    );

    assert_eq!(parse_host_udp_counters(missing), None);
    assert_eq!(parse_host_udp_counters(malformed), None);
}

#[test]
fn host_udp_json_is_opt_in_and_phase_complete() {
    let sample = HostUdpCounters {
        in_datagrams: 11,
        no_ports: 12,
        in_errors: 13,
        out_datagrams: 14,
        rcvbuf_errors: 15,
        sndbuf_errors: 16,
    };
    let samples = HostUdpSamples {
        connect: Some(sample),
        steady: Some(HostUdpCounters {
            in_datagrams: 21,
            ..sample
        }),
        drain: Some(HostUdpCounters {
            in_datagrams: 31,
            ..sample
        }),
        idle: Some(HostUdpCounters {
            in_datagrams: 41,
            ..sample
        }),
    };

    assert_eq!(host_udp_json(false, &samples), None);
    assert_eq!(
        parse_report(&host_udp_json(true, &HostUdpSamples::default()).unwrap()),
        serde_json::json!({"connect":null,"steady":null,"drain":null,"idle":null})
    );
    assert_eq!(
        host_udp_json(true, &samples),
        Some(concat!(
            "{\"connect\":{\"InDatagrams\":11,\"NoPorts\":12,\"InErrors\":13,\"OutDatagrams\":14,\"RcvbufErrors\":15,\"SndbufErrors\":16},",
            "\"steady\":{\"InDatagrams\":21,\"NoPorts\":12,\"InErrors\":13,\"OutDatagrams\":14,\"RcvbufErrors\":15,\"SndbufErrors\":16},",
            "\"drain\":{\"InDatagrams\":31,\"NoPorts\":12,\"InErrors\":13,\"OutDatagrams\":14,\"RcvbufErrors\":15,\"SndbufErrors\":16},",
            "\"idle\":{\"InDatagrams\":41,\"NoPorts\":12,\"InErrors\":13,\"OutDatagrams\":14,\"RcvbufErrors\":15,\"SndbufErrors\":16}}"
        ).to_string())
    );
}

#[test]
fn percentile_picks_expected_ranks() {
    let sorted = [1u64, 2, 3, 4, 5, 6, 7, 8, 9, 10];
    assert_eq!(percentile(&sorted, 0.50), Some(6));
    assert_eq!(percentile(&sorted, 0.99), Some(10));
    assert_eq!(percentile(&[], 0.5), None);
}

fn phase_barrier_options(
    role: Role,
    dir: Option<&str>,
    id: &str,
    parties: usize,
    timeout_ms: u64,
) -> Options {
    let mut options = Options::defaults();
    options.role = role;
    options.phase_barrier_id = Some(id.to_string());
    options.phase_barrier_dir = dir.map(str::to_string);
    options.phase_barrier_parties = parties;
    options.phase_barrier_timeout = Duration::from_millis(timeout_ms);
    options
}

fn barrier_of(options: &Options) -> PhaseBarrier {
    phase_barrier_config(options)
        .expect("a valid barrier set")
        .expect("a barrier is configured")
}

fn unique_phase_barrier_dir(label: &str) -> String {
    let dir = std::env::temp_dir().join(format!(
        "g6-phase-barrier-{label}-{}-{}",
        std::process::id(),
        monotonic_ns()
    ));
    dir.to_string_lossy().into_owned()
}

#[test]
fn phase_barrier_synchronizes_three_roles_with_shared_release() {
    let dir = unique_phase_barrier_dir("success");
    let id = format!("barrier-{}", monotonic_ns());
    let roles = [Role::Realm, Role::Publisher, Role::RaidSubscriber];
    let mut workers = Vec::new();
    for role in roles {
        let options = phase_barrier_options(role, Some(&dir), &id, 3, 1_000);
        workers.push(std::thread::spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            rt.block_on(wait_for_phase_barrier(&barrier_of(&options), None))
                .unwrap()
        }));
    }
    let proofs = workers
        .into_iter()
        .map(|worker| worker.join().unwrap())
        .collect::<Vec<_>>();
    assert_eq!(proofs.len(), 3);
    let first = &proofs[0];
    assert!(first.ready_monotonic_ns > 0);
    assert!(first.release_monotonic_ns > 0);
    assert_eq!(first.steady_enter_unix_ms, 0);
    assert_eq!(first.steady_enter_monotonic_ns, 0);
    let mut seen_roles = proofs
        .iter()
        .map(|proof| proof.role.as_str())
        .collect::<Vec<_>>();
    seen_roles.sort_unstable();
    assert_eq!(seen_roles, vec!["publisher", "raid-subscriber", "realm"]);
    for proof in &proofs {
        assert_eq!(proof.id, id);
        assert_eq!(proof.parties, 3);
        assert_eq!(proof.release_unix_ms, first.release_unix_ms);
        assert_eq!(proof.release_monotonic_ns, first.release_monotonic_ns);
        assert!(proof.ready_unix_ms <= proof.release_unix_ms);
        assert!(proof.ready_monotonic_ns <= proof.release_monotonic_ns);
    }
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn phase_barrier_times_out_when_parties_never_arrive() {
    let dir = unique_phase_barrier_dir("timeout");
    let options = phase_barrier_options(
        Role::Realm,
        Some(&dir),
        &format!("timeout-{}", monotonic_ns()),
        2,
        50,
    );
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let err = rt
        .block_on(wait_for_phase_barrier(&barrier_of(&options), None))
        .unwrap_err()
        .to_string();
    assert!(err.contains("timed out"), "{err}");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn phase_barrier_rejects_missing_dir_configuration() {
    let options = phase_barrier_options(
        Role::Realm,
        None,
        &format!("missing-dir-{}", monotonic_ns()),
        3,
        50,
    );
    let err = phase_barrier_config(&options).unwrap_err().to_string();
    assert!(err.contains("phase-barrier-dir is required"), "{err}");
}

#[test]
fn a_bad_phase_barrier_set_is_refused_when_parsing_not_at_the_barrier() {
    let refusal = |args: [&str; 2]| match parse_args_from(args.map(String::from).into_iter()) {
        Ok(_) => panic!("{args:?} parsed"),
        Err(e) => e.to_string(),
    };
    let err = refusal(["--phase-barrier-dir", "/nonexistent"]);
    assert!(err.contains("phase-barrier-id is required"), "{err}");
    let err = refusal(["--phase-barrier-id", "scan-1"]);
    assert!(err.contains("phase-barrier-dir is required"), "{err}");
}

#[test]
fn phase_barrier_json_includes_monotonic_fields() {
    let json = PhaseBarrierProof {
        id: "barrier".to_string(),
        role: "realm".to_string(),
        parties: 3,
        ready_unix_ms: 100,
        ready_monotonic_ns: 200,
        release_unix_ms: 300,
        release_monotonic_ns: 400,
        steady_enter_unix_ms: 500,
        steady_enter_monotonic_ns: 600,
    }
    .to_json();
    assert_eq!(parse_report(&json)["readyMonotonicNs"], 200);
    assert_eq!(parse_report(&json)["releaseMonotonicNs"], 400);
    assert_eq!(parse_report(&json)["steadyEnterMonotonicNs"], 600);
}

#[test]
fn endpoint_modes_enforce_caps_port_ranges_and_file_limits() {
    assert!(validate_endpoint_configuration(250, false, None, Some(1024)).is_ok());
    assert!(
        validate_endpoint_configuration(251, false, None, Some(1024))
            .unwrap_err()
            .to_string()
            .contains("loopback-distinct-IP mode supports at most 250")
    );
    assert!(validate_endpoint_configuration(512, true, None, Some(1024)).is_ok());
    assert!(validate_endpoint_configuration(512, false, Some(45_000), Some(1024)).is_ok());
    assert!(
        validate_endpoint_configuration(512, false, Some(65_100), Some(2048))
            .unwrap_err()
            .to_string()
            .contains("port range")
    );
    assert!(
        validate_endpoint_configuration(512, true, None, Some(550))
            .unwrap_err()
            .to_string()
            .contains("file-descriptor")
    );
}

#[test]
fn fixed_source_port_mapping_is_stable_and_wildcard_bound() {
    assert_eq!(
        fixed_source_address(45_000, 0).unwrap(),
        SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 45_000),
    );
    assert_eq!(
        fixed_source_address(45_000, 511).unwrap(),
        SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 45_511),
    );
    assert!(fixed_source_address(65_535, 1).is_err());
}

#[test]
fn connect_start_rate_uses_monotonic_exact_offsets() {
    assert_eq!(connect_start_offset(0, 250), Duration::ZERO);
    assert_eq!(connect_start_offset(1, 250), Duration::from_millis(4));
    assert_eq!(
        connect_start_offset(4_999, 250),
        Duration::from_millis(19_996),
    );
    assert_eq!(connect_start_offset(4_999, 0), Duration::ZERO);
    assert_eq!(achieved_connect_start_rate(&[]), None);
    assert_eq!(achieved_connect_start_rate(&[0]), None);
    assert_eq!(
        achieved_connect_start_rate(&[0, 4_000_000, 8_000_000]),
        Some(250.0),
    );

    let mut out_of_order = vec![8_000_000, 0, 4_000_000];
    let proof = ConnectStartProof::from_offsets(3, &mut out_of_order);
    assert_eq!(
        proof,
        ConnectStartProof {
            offered: 3,
            achieved: 3,
            achieved_rate_per_sec: Some(250.0),
        }
    );
    assert_eq!(
        proof.to_json(),
        "{\"offered\":3,\"achieved\":3,\"achievedRatePerSec\":250.000}"
    );
}

#[test]
fn connect_control_values_fail_closed() {
    assert!(validate_connect_concurrency(1).is_ok());
    assert!(
        validate_connect_concurrency(0)
            .unwrap_err()
            .to_string()
            .contains("positive integer")
    );
    assert_eq!(
        parse_strict::<u64>("--connect-rate-per-sec", Some("0".into())).unwrap(),
        0
    );
    assert!(parse_strict::<u64>("--connect-rate-per-sec", Some("-1".into())).is_err());
    assert!(parse_strict::<u64>("--connect-rate-per-sec", None).is_err());
}

#[test]
fn endpoint_mapping_serializes_actual_addresses_in_order() {
    let addresses = [
        SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 45_000),
        SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 45_001),
    ];
    assert_eq!(
        endpoint_source_addresses_json(&addresses),
        "\"0.0.0.0:45000\",\"0.0.0.0:45001\""
    );
}

#[test]
fn endpoint_assignment_remains_round_robin_and_balanced() {
    assert_eq!(endpoint_index(0, 512), 0);
    assert_eq!(endpoint_index(511, 512), 511);
    assert_eq!(endpoint_index(512, 512), 0);
    let mut counts = vec![0usize; 512];
    let endpoint_count = counts.len();
    for session in 0..5_000 {
        counts[endpoint_index(session, endpoint_count)] += 1;
    }
    assert_eq!(
        counts.iter().max().unwrap() - counts.iter().min().unwrap(),
        1
    );
}

#[test]
fn fixed_source_port_collision_is_refused_without_fallback() {
    let held = std::net::UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).unwrap();
    let port = held.local_addr().unwrap().port();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let _guard = runtime.enter();
    let config = validate_endpoint_configuration(1, false, Some(port), None).unwrap();
    let error = match build_endpoints(&config, None) {
        Ok(_) => panic!("fixed source port collision unexpectedly succeeded"),
        Err(error) => error.to_string(),
    };
    assert!(error.contains("fixed source bind"), "{error}");
}

fn ack_buf(sent_ns: u64) -> [u8; STAMP_BYTES_V3] {
    let mut buf = [0u8; STAMP_BYTES_V3];
    write_stamp_v3(&mut buf, 0, 0, 1, CLASS_ACK);
    buf[28..36].copy_from_slice(&sent_ns.to_le_bytes());
    buf[36..44].copy_from_slice(&1_000_000u64.to_le_bytes());
    buf
}

/// Per-shard attribution mirrors the process-wide windows exactly for the
/// session's own shard and touches no other shard.
#[test]
fn per_shard_windows_mirror_the_process_windows_for_the_sessions_shard() {
    let shared = Shared::with_shards(4, 4);
    let sent_ns = monotonic_ns();
    let buf = ack_buf(sent_ns);
    record_arrival(
        &buf,
        sent_ns + 5_000_000,
        false,
        PHASE_STEADY,
        &shared,
        shared.shard(Some(2)),
    );
    record_arrival(
        &buf,
        sent_ns + 5_000_000,
        false,
        PHASE_STORM,
        &shared,
        shared.shard(Some(2)),
    );
    record_arrival(
        &buf,
        sent_ns + 5_000_000,
        true,
        PHASE_STORM,
        &shared,
        shared.shard(Some(2)),
    );
    let shard = &shared.shards[2];
    assert_eq!(parse_report(&shard.steady_drain.rtt.to_json())["count"], 1);
    assert_eq!(
        shared.steady_drain.rtt.to_json(),
        shard.steady_drain.rtt.to_json()
    );
    assert_eq!(
        shared.storm_survivors.rtt.to_json(),
        shard.storm_survivors.rtt.to_json()
    );
    assert_eq!(
        parse_report(&shard.storm_survivors.rtt.to_json())["count"],
        1
    );
    for other in [0usize, 1, 3] {
        assert_eq!(
            parse_report(&shared.shards[other].steady_drain.rtt.to_json())["count"],
            0
        );
    }
    // Losses: a steady loss lands in steady + steadyDrain of the shard; a
    // severed session closing at the sever flip is never a loss.
    record_session_loss(PHASE_STEADY, false, &shared, shared.shard(Some(1)));
    assert_eq!(
        shared.shards[1]
            .steady
            .counters
            .sessions_lost
            .load(Ordering::Relaxed),
        1
    );
    assert_eq!(
        shared.shards[1]
            .steady_drain
            .counters
            .sessions_lost
            .load(Ordering::Relaxed),
        1
    );
    record_session_loss(PHASE_SEVER, true, &shared, shared.shard(Some(1)));
    assert_eq!(shared.sessions.lost.load(Ordering::Relaxed), 1);
    // The live gauge is what sessionsByShard reports.
    shared.shard_live(Some(3), 1);
    shared.shard_live(Some(3), 1);
    shared.shard_live(Some(3), -1);
    shared.shard_live(None, 1);
    assert_eq!(shared.shard_live_snapshot(), Some(vec![0, 0, 0, 1]));
    assert_eq!(Shared::new(1).shard_live_snapshot(), None);
}

#[test]
fn sever_phase_has_no_send_window_and_records_no_window() {
    assert_eq!(send_window_kind(PHASE_SEVER), None);
    assert!(!phase_records_steady_drain(PHASE_SEVER));
    assert!(!phase_records_storm_survivors(PHASE_SEVER, false));
}

#[test]
fn arms_options_are_validated_as_a_set() {
    let base = Options::defaults();
    assert!(validate_arms_options(&base).is_ok());
    assert!(!base.arms_enabled());
    let targeted = Options {
        shard_count: Some(24),
        target_slot: Some(23),
        ..Options::defaults()
    };
    assert!(validate_arms_options(&targeted).is_ok());
    assert_eq!(
        targeted.dcid_plan(),
        Some(DcidPlan {
            len: 20,
            shard_count: 24,
            target_slot: Some(23)
        })
    );
    assert!(
        validate_arms_options(&Options {
            target_slot: Some(24),
            ..targeted.clone()
        })
        .is_err()
    );
    assert!(
        validate_arms_options(&Options {
            shard_count: None,
            ..targeted.clone()
        })
        .is_err()
    );
    assert!(
        validate_arms_options(&Options {
            dcid_len: 11,
            ..Options::defaults()
        })
        .is_err()
    );
    assert!(
        validate_arms_options(&Options {
            dcid_len: 11,
            ..targeted.clone()
        })
        .is_ok()
    );
    // An explicit-membership realm refuses a passive tail.
    let explicit = Options {
        raid_membership_explicit: true,
        sessions: 10,
        active_workload_sessions: Some(8),
        ..Options::defaults()
    };
    assert!(validate_arms_options(&explicit).is_err());
    assert!(
        validate_arms_options(&Options {
            active_workload_sessions: Some(10),
            ..explicit.clone()
        })
        .is_ok()
    );
    assert!(
        validate_arms_options(&Options {
            role: Role::RaidSubscriber,
            ..explicit.clone()
        })
        .is_ok()
    );
    // An anchored storm needs a cohort.
    assert!(
        validate_arms_options(&Options {
            storm_anchored: true,
            ..Options::defaults()
        })
        .is_err()
    );
    assert!(
        validate_arms_options(&Options {
            storm_anchored: true,
            storm_cohort: 5,
            ..Options::defaults()
        })
        .is_ok()
    );
    // A sharded storm must be anchored to keep shard attribution.
    assert!(
        validate_arms_options(&Options {
            storm_cohort: 5,
            ..targeted.clone()
        })
        .is_err()
    );
    assert!(
        validate_arms_options(&Options {
            storm_cohort: 5,
            storm_anchored: true,
            ..targeted.clone()
        })
        .is_ok()
    );
    assert!(
        validate_arms_options(&Options {
            storm_cohort: 5,
            ..Options::defaults()
        })
        .is_ok()
    );
}

#[test]
fn arms_report_is_valid_json_shaped_and_keyed_by_server_id() {
    let options = Options {
        shard_count: Some(3),
        target_slot: Some(1),
        storm_anchored: true,
        storm_cohort: 2,
        raid_membership_explicit: true,
        ..Options::defaults()
    };
    let shared = Shared::with_shards(4, 3);
    shared.reconnect_initial_late.record_signed(2_000_000);
    shared.reconnect_initials.fetch_add(1, Ordering::Relaxed);
    let anchored = AnchoredStorm {
        sever_unix_ms: Some(10),
        ..AnchoredStorm::default()
    };
    let json = arms_json(
        &options,
        &shared,
        ArmsSnapshots {
            steady_entry: Some(&[1, 2, 3]),
            storm_end: None,
            idle: Some(&[0, 0, 0]),
        },
        &anchored,
    );
    let report = parse_report(&json);
    assert_eq!(report["shardCount"], 3);
    assert_eq!(report["targetSlot"], 1);
    assert_eq!(report["targetServerId"], 2);
    assert_eq!(report["dcidLen"], 20);
    assert_eq!(report["serverCidLen"], 11);
    assert_eq!(report["dcidHashPlaced"], true);
    assert_eq!(report["raidMembership"], "explicit");
    assert_eq!(
        report["sessionsByShard"],
        serde_json::json!({"steadyEntry":{"1":1,"2":2,"3":3},"stormEnd":null,"idle":{"1":0,"2":0,"3":0}})
    );
    let shards = report["shards"].as_object().unwrap();
    assert_eq!(shards.len(), 3);
    for id in ["1", "2", "3"] {
        assert!(shards[id]["steady"].is_object());
    }
    let storm = &report["storm"];
    assert_eq!(storm["timeline"], "anchored");
    assert_eq!(storm["severUnixMs"], 10);
    assert_eq!(storm["reconnectInitials"], 1);
    assert_eq!(storm.get("severBarrier"), Some(&serde_json::Value::Null));
}

#[test]
fn staged_phase_barrier_uses_its_own_id() {
    let dir = unique_phase_barrier_dir("staged");
    let id = format!("stage-{}", monotonic_ns());
    let options = phase_barrier_options(Role::Realm, Some(&dir), &id, 1, 1_000);
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let barrier = barrier_of(&options);
    let steady = rt.block_on(wait_for_phase_barrier(&barrier, None)).unwrap();
    let sever = rt
        .block_on(wait_for_phase_barrier(&barrier, Some("sever")))
        .unwrap();
    assert_eq!(steady.id, id);
    assert_eq!(sever.id, format!("{id}-sever"));
    assert!(Path::new(&dir).join(format!("{id}-sever.release")).exists());
    assert!(sever.release_monotonic_ns >= steady.release_monotonic_ns);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn reflected_zero_dwell_is_a_sample_but_missing_echo_is_not() {
    let shared = Shared::new(1);
    let shard = ShardStats::default();
    let mut ack = [0; 48];
    ack[..4].copy_from_slice(&[0x54, 0x4c, 3, 0]);
    ack[44] = 2;
    record_arrival(&ack, 44, false, PHASE_STEADY, &shared, Some(&shard));
    for window in [&shared.lifetime, &shared.steady_drain, &shard.steady_drain] {
        assert_eq!(parse_report(&window.server_hold.to_json())["count"], 0);
    }
    ack[28] = 40;
    record_arrival(&ack, 44, false, PHASE_STEADY, &shared, Some(&shard));
    for window in [&shared.lifetime, &shared.steady_drain, &shard.steady_drain] {
        let hold = parse_report(&window.server_hold.to_json());
        assert_eq!(hold["count"], 1, "reflected zero dwell must be recorded");
        assert_eq!(hold["buckets"], serde_json::json!([[0, 1]]));
        assert_eq!(
            parse_report(&window.rtt.to_json())["buckets"],
            serde_json::json!([[4, 1]])
        );
    }
    assert_eq!(
        parse_report(&shared.storm_survivors.server_hold.to_json())["count"],
        0
    );
}

#[tokio::test]
async fn joining_sessions_reports_a_panicked_one_and_accepts_aborted_ones() {
    let parked = tokio::spawn(std::future::pending::<()>());
    parked.abort();
    let mut handles = vec![tokio::spawn(async {}), parked];
    assert!(join_sessions(&mut handles).await.is_ok());

    let mut handles = vec![
        tokio::spawn(async {}),
        tokio::spawn(async { panic!("session task bug") }),
    ];
    let err = join_sessions(&mut handles).await.unwrap_err();
    assert_eq!(err.to_string(), "mmo-client: 1 session task(s) panicked");
}
