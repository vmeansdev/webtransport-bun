use super::{
    ArrivalProfile, ClientMode, Counters, DatagramSchedule, LatencyProbe,
    count_refused_after_accept, load_summary_json, parse_arrival_profile, parse_client_mode,
    parse_or_default, session_load_pending,
};
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

fn schedule(period_ns: u64, anchor: Instant) -> DatagramSchedule {
    DatagramSchedule {
        anchor,
        anchor_ns: 1_000_000_000,
        period_ns,
        burst: 1,
        index: 1,
    }
}

#[test]
fn parse_arrival_profile_accepts_tick_and_falls_back_otherwise() {
    assert_eq!(parse_arrival_profile(Some("tick")), ArrivalProfile::Tick);
    assert_eq!(parse_arrival_profile(None), ArrivalProfile::Uniform);
    assert_eq!(
        parse_arrival_profile(Some("burst")),
        ArrivalProfile::Uniform
    );
}

#[test]
fn uniform_arrivals_spread_over_one_period_and_tick_arrivals_share_its_start() {
    let offsets = |profile: ArrivalProfile| -> Vec<u64> {
        (0..4).map(|i| profile.offset_ns(1_000, i, 4)).collect()
    };
    assert_eq!(offsets(ArrivalProfile::Uniform), [0, 250, 500, 750]);
    assert_eq!(offsets(ArrivalProfile::Tick), [0, 0, 0, 0]);
    assert_eq!(ArrivalProfile::Uniform.offset_ns(1_000, 0, 1), 0);
}

#[test]
fn schedule_deadlines_advance_by_one_period() {
    let anchor = Instant::now();
    let mut sched = schedule(1_000_000, anchor);
    assert_eq!(sched.deadline(), anchor + Duration::from_millis(1));
    assert_eq!(sched.intended_ns(), 1_001_000_000);
    sched.index += 1;
    assert_eq!(sched.deadline(), anchor + Duration::from_millis(2));
    assert_eq!(sched.intended_ns(), 1_002_000_000);
}

/// The bench derives requested volume from `driveWindowSec`, so it has to be
/// the longest window a session actually offered load for — not the nominal
/// duration, and not an average dragged down by a session that died early.
#[test]
fn drive_window_reports_the_longest_session_and_the_mean() {
    let probe = LatencyProbe::default();
    probe.record_drive(30_000_000_000);
    probe.record_drive(60_000_000_000);
    probe.record_drive(45_750_000_000);
    let report = |probe: &LatencyProbe| {
        serde_json::from_str::<serde_json::Value>(&probe.to_json(ArrivalProfile::Uniform, 100.0))
            .expect("drive report must be valid JSON")
    };
    let json = report(&probe);
    assert_eq!(
        json["driveWindowSec"], 60.0,
        "maximum must include middle session"
    );
    assert_eq!(
        json["driveWindowMeanSec"], 45.25,
        "fractional mean drive window"
    );
    assert_eq!(json["sessionsDriving"], 3);

    let json = report(&LatencyProbe::default());
    assert_eq!(json["driveWindowSec"], 0.0);
    assert_eq!(json["driveWindowMeanSec"], 0.0);
    assert_eq!(json["sessionsDriving"], 0);
}

#[test]
fn schedule_catches_up_past_missed_deadlines_instead_of_running_away() {
    let anchor = Instant::now();
    let mut sched = schedule(1_000_000, anchor);
    // 10 ms of wall clock burned means ten 1 ms events are gone.
    let skipped = sched.catch_up(anchor + Duration::from_millis(10));
    assert_eq!(skipped, 10);
    assert_eq!(sched.index, 11);
    // A second catch-up at the same instant is a no-op.
    assert_eq!(sched.catch_up(anchor + Duration::from_millis(10)), 0);
}

#[test]
fn first_datagram_due_at_the_duration_boundary_survives_a_simultaneous_stream_tick() {
    let second = Duration::from_secs(1);
    let anchor = Instant::now();
    let sched = schedule(second.as_nanos() as u64, anchor);
    let first_due = sched.deadline().duration_since(anchor);
    // The stream branch won the select and finished just after both timers fired.
    let elapsed = second + Duration::from_millis(1);
    assert!(session_load_pending(elapsed, second, Some(first_due)));
    assert!(!session_load_pending(elapsed, second, None));
    assert!(!session_load_pending(elapsed, second, Some(second * 2)));
}

#[test]
fn parse_or_default_parses_valid_integer() {
    let parsed: usize = parse_or_default("--sessions", Some("42".to_string()), 100);
    assert_eq!(parsed, 42);
}

#[test]
fn parse_or_default_falls_back_on_invalid_integer() {
    let parsed: usize = parse_or_default("--sessions", Some("not-a-number".to_string()), 100);
    assert_eq!(parsed, 100);
}

#[test]
fn parse_or_default_falls_back_on_missing_value() {
    let parsed: u64 = parse_or_default("--duration", None, 30);
    assert_eq!(parsed, 30);
}

#[test]
fn parse_client_mode_parses_reconnect() {
    assert_eq!(parse_client_mode(Some("reconnect")), ClientMode::Reconnect);
}

#[test]
fn parse_client_mode_falls_back_on_unknown_values() {
    assert_eq!(parse_client_mode(Some("unknown")), ClientMode::Load);
}

#[test]
fn load_summary_json_reports_observed_reconnects() {
    let counters = Counters::default();
    counters.reconnects_ok.store(3, Ordering::Relaxed);
    let summary = load_summary_json(ClientMode::Reconnect, &counters);
    let report: serde_json::Value =
        serde_json::from_str(&summary).expect("valid load summary JSON");
    assert_eq!(report["observedReconnects"], 3);
}

#[test]
fn a_refusal_after_accept_moves_the_session_from_ok_to_refused() {
    let counters = Counters::default();
    counters.sessions_ok.store(5, Ordering::Relaxed);
    counters.sessions_err.store(2, Ordering::Relaxed);
    count_refused_after_accept(&counters, &"E_LIMIT_EXCEEDED");
    assert_eq!(counters.sessions_ok.load(Ordering::Relaxed), 4);
    assert_eq!(counters.sessions_err.load(Ordering::Relaxed), 3);
}

#[test]
fn reader_echo_requires_this_session_and_an_already_sent_sequence_in_window() {
    let id = "run:2:3";
    assert!(super::valid_echo(b"run:2:3:0", id, 1, true));
    for msg in [
        "other:2:3:0",
        "run:9:3:0",
        "run:2:4:0",
        "run:2:3:1",
        "run:2:3:00",
    ] {
        assert!(!super::valid_echo(msg.as_bytes(), id, 1, true));
    }
    assert!(!super::valid_echo(b"run:2:3:0", id, 1, false));
}

#[test]
fn failed_send_does_not_consume_a_reader_sequence_or_credit_bytes() {
    let counters = Counters::default();
    let mut sent = 0;
    super::stats::record_datagram(&counters, &mut sent, 19, true);
    super::stats::record_datagram(&counters, &mut sent, 31, false);
    super::stats::record_datagram(&counters, &mut sent, 7, true);
    assert_eq!(sent, 2);
    assert_eq!(counters.datagrams_sent.load(Ordering::Relaxed), 2);
    assert_eq!(counters.datagram_bytes_sent.load(Ordering::Relaxed), 26);
    assert_eq!(counters.datagrams_err.load(Ordering::Relaxed), 1);
}

#[test]
fn delayed_wakes_preserve_uniform_offsets_without_catch_up_bursts() {
    let base = Instant::now();
    for offset in [0, 500] {
        let mut grid = schedule(1_000_000, base + Duration::from_micros(offset));
        grid.index += 1;
        assert_eq!(grid.catch_up(base + Duration::from_micros(3750)), 2);
        assert_eq!(grid.deadline(), base + Duration::from_micros(4000 + offset));
    }
}

#[cfg(target_os = "linux")]
#[test]
fn feedback_socket_keeps_dual_stack_and_respects_linux_limits() {
    use socket2::{Domain, Socket, Type};
    let default = Socket::new(Domain::IPV6, Type::DGRAM, None)
        .unwrap()
        .recv_buffer_size()
        .unwrap();
    let max: usize = std::fs::read_to_string("/proc/sys/net/core/rmem_max")
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    let socket = Socket::from(super::socket::feedback_socket().unwrap());
    assert!(!socket.only_v6().unwrap());
    assert_ne!(socket.local_addr().unwrap().as_socket().unwrap().port(), 0);
    assert_eq!(
        socket.recv_buffer_size().unwrap(),
        default.max(2 * max.min(4194304))
    );
}

#[test]
fn direct_window_starts_on_phase_and_leaves_one_period_for_final_dispatch() {
    let anchor = Instant::now();
    for offset in [0, 500, 999] {
        let mut grid = schedule(1_000_000, anchor + Duration::from_micros(offset));
        let ready = anchor + Duration::from_micros(1001);
        let start = grid.window_start(ready, true);
        assert!(start > ready && start <= ready + Duration::from_millis(1));
        assert_eq!(
            (start - anchor).as_nanos() % 1_000_000,
            offset as u128 * 1000
        );
        grid.index += 179_999;
        assert_eq!(
            grid.deadline() + Duration::from_millis(1),
            start + Duration::from_secs(180)
        );
        let mut timer = schedule(1_000_000, anchor + Duration::from_micros(offset));
        assert_eq!(timer.window_start(ready, false), ready);
    }
}

#[tokio::test]
async fn idle_load_opens_no_stream_and_sends_no_datagram_even_at_the_first_tick() {
    use wtransport::{Endpoint, Identity, ServerConfig};
    tokio::time::timeout(Duration::from_secs(8), async {
        let server = Endpoint::server(
            ServerConfig::builder()
                .with_bind_default(0)
                .with_identity(Identity::self_signed(["localhost"]).unwrap())
                .build(),
        )
        .unwrap();
        let client = Endpoint::client(super::socket::client_config()).unwrap();
        let url = format!("https://127.0.0.1:{}", server.local_addr().unwrap().port());
        let (conn, peer) = tokio::join!(client.connect(&url), async {
            server.accept().await.await.unwrap().accept().await.unwrap()
        });
        let counters = Counters::default();
        let mut grid = schedule(1_000_000, Instant::now());
        grid.burst = 0;
        super::run_session(
            conn.unwrap(),
            Duration::from_millis(50),
            super::SessionLoad {
                stream_deadline: std::time::Instant::now() + std::time::Duration::from_secs(8),
                diagnostic_index: 0,
                stream_phase: Duration::ZERO,
                clock: None,
                datagrams_per_sec: 0,
                reader: None,
                schedule: grid,
                streams_per_sec: 0,
                payload_bytes: 0,
                latency: None,
                join: None,
            },
            &counters,
        )
        .await;
        assert_eq!(counters.datagrams_sent.load(Ordering::Relaxed), 0);
        assert_eq!(counters.streams_opened.load(Ordering::Relaxed), 0);
        assert_eq!(counters.streams_err.load(Ordering::Relaxed), 0);
        assert_eq!(counters.datagrams_err.load(Ordering::Relaxed), 0);
        drop(peer);
    })
    .await
    .expect("idle session did not finish within the watchdog");
}

#[test]
fn zero_datagram_rate_disables_both_arrival_profiles() {
    for profile in [ArrivalProfile::Uniform, ArrivalProfile::Tick] {
        assert_eq!(super::arrival_grid(profile, 0, 64, false, 1).1, 0);
        assert_eq!(
            super::arrival_grid(profile, 64, 64, false, 1),
            (15_625_000, 1)
        );
    }
}

#[test]
fn timer_cannot_send_a_sixty_first_datagram_after_the_window() {
    let start = Instant::now();
    let end = start + Duration::from_secs(60);
    for phase in [0, 1, 500, 999] {
        let due = |i: u64| start + Duration::from_millis(phase + 1000 * i);
        for i in 0..=60 {
            assert_eq!(
                super::timer_send_allowed(due(i), end, due(i), i == 0),
                i < 60,
                "timer phase={phase} index={i}"
            );
        }
        assert_eq!(
            (0..=60)
                .filter(|&i| super::timer_send_allowed(due(i), end, due(i), i == 0))
                .count(),
            60
        );
    }
    let late = end + Duration::from_millis(5);
    assert!(!super::timer_send_allowed(start, end, late, false));
    assert!(super::timer_send_allowed(end, end, late, true));
    assert!(!super::timer_send_allowed(late, end, late, true));
}

#[test]
fn future_uniform_phase_contributes_the_first_timer_slot() {
    let base = Instant::now();
    for session in 0..20 {
        let phase = Duration::from_millis(50 * session);
        let ready = base + Duration::from_millis(5 + 10 * session);
        let mut grid = schedule(1_000_000_000, base + phase);
        grid.anchor_ns = phase.as_nanos() as u64;
        let start = grid.window_start(ready, false);
        assert_eq!(start, ready);
        let first = if session == 0 {
            Duration::from_secs(1)
        } else {
            phase
        };
        let end = ready + Duration::from_secs(5);
        for slot in 0..5 {
            let at = first + Duration::from_secs(slot);
            assert_eq!(
                grid.deadline(),
                base + at,
                "first in-window uniform phase for session {session} slot {slot}"
            );
            assert_eq!(grid.intended_ns(), at.as_nanos() as u64);
            assert!(grid.deadline() >= ready && grid.deadline() < end);
            grid.index += 1;
            assert_eq!(grid.catch_up(base + at), 0);
        }
        assert!(grid.deadline() >= end);
    }
}

#[tokio::test]
async fn soak_probe_and_workload_terminal_outcomes() {
    use wtransport::{Endpoint, Identity, ServerConfig};
    tokio::time::timeout(Duration::from_secs(8), async {
        let server = Endpoint::server(
            ServerConfig::builder()
                .with_bind_default(0)
                .with_identity(Identity::self_signed(["localhost"]).unwrap())
                .build(),
        ).unwrap();
        let client = Endpoint::client(super::socket::client_config()).unwrap();
        let url = format!("https://127.0.0.1:{}", server.local_addr().unwrap().port());
        let dial = || async {
            let (conn,peer)=tokio::join!(client.connect(&url),async {
                server.accept().await.await.unwrap().accept().await.unwrap()
            });
            (conn.unwrap(),peer)
        };
        let (conn,peer)=dial().await;
        let counters=Counters {soak:Some(super::SoakStats::default()), ..Default::default()};
        let stats=counters.soak.as_ref().unwrap();
        // An echo lost after submission and all four stream probes refused.
        tokio::join!(super::run_probe_suite(&conn,&counters,None), async {
            let packet=peer.receive_datagram().await.unwrap();
            assert!(packet.starts_with(b"probe:datagram-echo:"));
            peer.close(1u32.into(),b"probe rejected");
        });
        assert_eq!(counters.datagrams_sent.load(Ordering::Relaxed),1);
        assert_eq!(counters.datagrams_err.load(Ordering::Relaxed),1);
        assert_eq!(stats.report(), "load-client: accounting sessions=0 suites=1 probeSends=1 refusedStreams=0 datagrams=1/0/1 streams=4/0/4", "probe outcomes after submission");
        let (conn,peer)=dial().await;
        let mut grid=schedule(1_000_000, Instant::now());
        grid.burst=0;
        tokio::join!(super::run_session(conn, Duration::from_secs(1), super::SessionLoad { stream_deadline: std::time::Instant::now() + std::time::Duration::from_secs(8), diagnostic_index: 0,
            stream_phase:Duration::ZERO, clock:None, datagrams_per_sec:0, reader:None, schedule:grid,
            streams_per_sec:2, payload_bytes:0, latency:None, join:None,
        }, &counters),async {
            let mut reader=peer.accept_uni().await.unwrap();
            let mut buf=[0;128];
            let mut payload=Vec::new();
            while let Some(n)=reader.read(&mut buf).await.unwrap() {payload.extend_from_slice(&buf[..n]);}
            assert!(payload.starts_with(b"load:uni:"));
            let (_send, mut reader)=peer.accept_bi().await.unwrap();
            payload.clear();
            while let Some(n)=reader.read(&mut buf).await.unwrap() {payload.extend_from_slice(&buf[..n]);}
            assert!(payload.starts_with(b"load:bidi:"));
        });
        assert_eq!(counters.streams_opened.load(Ordering::Relaxed), 2, "peer-confirmed total opens");
        assert_eq!(counters.load_streams_opened.load(Ordering::Relaxed), 2, "peer-confirmed workload opens");
        assert_eq!(stats.report(), "load-client: accounting sessions=0 suites=1 probeSends=1 refusedStreams=0 datagrams=1/0/1 streams=6/2/4", "successful workload FIN counted once");
    }).await.expect("bounded soak outcome controls");
}

#[test]
fn final_stream_slot_boundaries() {
    use super::stream_timer::final_stream_slot;
    let end = Instant::now() + Duration::from_secs(1);
    let period = Duration::from_millis(500);
    let us = Duration::from_micros;
    assert_eq!(final_stream_slot(end, period, end), None, "exclusive end");
    assert_eq!(
        final_stream_slot(end + us(1), period, end),
        None,
        "past end"
    );
    for remaining in [500, 1000, 3000] {
        let due = end - us(remaining);
        assert_eq!(
            final_stream_slot(due, period, end),
            Some(due),
            "inclusive wake margin {remaining}"
        );
    }
    assert_eq!(
        final_stream_slot(end - us(3001), period, end),
        None,
        "outside precision window"
    );
    assert_eq!(
        final_stream_slot(end - us(1001), us(1000), end),
        None,
        "nonfinal slot"
    );
    assert_eq!(
        final_stream_slot(end - us(1000), us(1000), end),
        Some(end - us(1000)),
        "next tick at cutoff"
    );
}

#[tokio::test]
async fn precision_wake_keeps_the_due_time_and_leaves_the_interval_alone() {
    use super::stream_timer::stream_tick;
    use tokio::time::{interval_at, timeout};
    let now = Instant::now();
    let mut timer = interval_at(now.into(), Duration::from_secs(1));
    let due = now + Duration::from_millis(10);
    let limit = Duration::from_secs(1);
    let tick = timeout(limit, stream_tick(&mut timer, Some(due)))
        .await
        .unwrap();
    assert!(Instant::now() >= due, "submitted early");
    assert_eq!(tick, due, "precision tick keeps its schedule");
    assert_eq!(
        timeout(limit, stream_tick(&mut timer, None)).await.unwrap(),
        now,
        "ordinary interval tick"
    );
}

#[test]
fn timer_reader_tokens_stop_at_quota_and_exclusive_cutoff() {
    use super::pacing::reader_slot_available as available;
    let second = Duration::from_secs(1);
    let last = Duration::from_nanos(999_999_999);
    assert!(!available(0, 0, second, Duration::ZERO), "zero rate");
    assert!(
        !available(0, 3, Duration::ZERO, Duration::ZERO),
        "empty duration"
    );
    assert!(available(0, 1, second, last), "one token");
    assert!(!available(1, 1, second, last), "one token exhausted");
    assert!(!available(0, 1, second, second), "exclusive cutoff");
    // Three 333,333,333ns intervals fit before 1s, but a fourth
    // successful token at the last nanosecond is outside this quota.
    assert!(available(2, 3, second, last), "last valid token");
    assert!(!available(3, 3, second, last), "no phantom fourth token");
    assert!(available(5, 3, second * 2, second + last), "second window");
    assert!(
        !available(6, 3, second * 2, second + last),
        "quota across seconds"
    );
    let mut sent = 0;
    let counters = Counters::default();
    for success in [true, false, true, true] {
        assert!(
            available(sent, 3, second, last),
            "failed send leaves token available"
        );
        super::stats::record_datagram(&counters, &mut sent, 0, success);
    }
    assert_eq!(sent, 3);
    assert!(!available(sent, 3, second, last));
    assert_eq!(counters.datagrams_err.load(Ordering::Relaxed), 1);
}

pub(super) fn run_options() -> super::RunOptions<'static> {
    super::RunOptions {
        mode: ClientMode::Load,
        url: "https://127.0.0.1:4433/",
        num_sessions: 0,
        ramp: Duration::ZERO,
        duration: Duration::from_secs(60),
        datagrams_per_sec: 200,
        streams_per_sec: 2,
        reconnect_hold: Duration::ZERO,
        skip_probes: true,
        payload_bytes: 0,
        arrival: ArrivalProfile::Uniform,
        tick_hz: 64,
        latency_stamp: false,
        datagram_group: 1,
        budgets: super::ErrorBudgets {
            max_session_errors: 0,
            max_datagram_errors: 0,
            max_stream_errors: 0,
        },
    }
}

fn cli(args: &[&str]) -> Result<super::Cli, Box<dyn std::error::Error>> {
    super::parse_args(args.iter().map(|arg| (*arg).to_string()))
}

/// A typo must not run the default workload while the summary reports it as
/// the requested one.
#[test]
fn an_unknown_flag_is_refused_instead_of_running_on_defaults() {
    let err = cli(&["--datagram-per-sec", "5000"]).expect_err("an unknown flag must be refused");
    assert_eq!(
        err.to_string(),
        "load-client: unknown flag --datagram-per-sec"
    );
    let parsed = cli(&["--datagrams-per-sec", "5000", "--skip-probes"]).expect("known flags");
    assert_eq!(parsed.datagrams_per_sec, 5000);
    assert!(parsed.skip_probes);
}

/// The stream timer's period is whole nanoseconds; a faster rate rounds it to
/// zero, which tokio's interval refuses with a panic.
#[test]
fn a_stream_rate_whose_period_rounds_to_zero_is_refused() {
    let parsed = cli(&["--streams-per-sec", "1000000000"]).expect("one stream a nanosecond");
    assert_eq!(parsed.streams_per_sec, 1_000_000_000);
    let err = cli(&["--streams-per-sec", "3000000000"])
        .expect_err("a zero stream period must be refused");
    assert_eq!(err.to_string(), "--streams-per-sec exceeds 1000000000");
}

#[test]
fn a_group_stretches_the_uniform_period_and_keeps_the_rate() {
    let grid = |rate, group| super::arrival_grid(ArrivalProfile::Uniform, rate, 64, false, group);
    assert_eq!(grid(200, 1), (5_000_000, 1));
    assert_eq!(grid(200, 12), (60_000_000, 12));
    assert_eq!(grid(1000, 64), (64_000_000, 64));
    assert_eq!(grid(0, 12).1, 0);
    // Rates that do not divide a second keep their truncated period.
    assert_eq!(grid(1001, 1), (999_000, 1));
}

const GROUPED: [&str; 8] = [
    "--datagrams-per-sec",
    "200",
    "--streams-per-sec",
    "2",
    "--duration",
    "60",
    "--datagram-group",
    "12",
];

fn grouped(extra: &[&str]) -> Result<super::Cli, String> {
    cli(&[&GROUPED, extra].concat()).map_err(|e| e.to_string())
}

#[test]
fn a_datagram_group_is_a_strict_integer_from_1_to_64() {
    assert_eq!(cli(&[]).expect("defaults").datagram_group, 1);
    assert_eq!(grouped(&[]).expect("the scenario").datagram_group, 12);
    for value in ["0", "65", "-1", "", "12.0", "1e1", "twelve"] {
        assert!(
            grouped(&["--datagram-group", value]).is_err(),
            "accepted {value:?}"
        );
    }
    assert_eq!(
        grouped(&["--datagram-group"]).expect_err("no value"),
        "missing --datagram-group"
    );
    let widest = grouped(&["--datagram-group", "64", "--duration", "8"]);
    assert_eq!(widest.expect("64 is allowed").datagram_group, 64);
}

#[test]
fn a_datagram_group_is_refused_wherever_it_could_not_be_exact() {
    let clocked = "needs uniform, unstamped, unpadded datagrams with streams or at 1000/s";
    let whole = "needs a whole number of groups in --duration";
    for (extra, reason) in [
        (&["--mode", "reconnect"][..], "needs --mode load"),
        (&["--arrival", "tick"], clocked),
        (&["--latency-stamp", "--payload-bytes", "64"], clocked),
        (&["--payload-bytes", "64"], clocked),
        (&["--streams-per-sec", "0"], clocked),
        (
            &["--datagrams-per-sec", "199"],
            "needs --datagrams-per-sec >= 200",
        ),
        (
            &["--datagrams-per-sec", "0"],
            "needs --datagrams-per-sec >= 200",
        ),
        (
            &["--datagrams-per-sec", "700"],
            "needs a whole number of nanoseconds per group",
        ),
        (&["--duration", "31"], whole),
        (&["--duration", "18446744073709551612"], whole),
    ] {
        assert_eq!(
            grouped(extra).expect_err("must be refused"),
            format!("--datagram-group 12 {reason}"),
            "{extra:?}"
        );
        // The same options without a group stay accepted.
        let single = [extra, &["--datagram-group", "1"]].concat();
        assert!(grouped(&single).is_ok(), "refused {single:?}");
    }
}

#[test]
fn a_datagram_group_is_refused_with_schedule_diagnostics() {
    let mut parsed = grouped(&[]).expect("the scenario");
    assert_eq!(super::check_datagram_group(&parsed, false), Ok(()));
    assert_eq!(
        super::check_datagram_group(&parsed, true),
        Err("--datagram-group 12 cannot run with LOAD_SCHEDULE_DIAGNOSTICS".into())
    );
    parsed.datagram_group = 1;
    assert_eq!(super::check_datagram_group(&parsed, true), Ok(()));
}

/// Without the clock the sessions would send on Tokio timers and the summary
/// would still look like a grouped run.
#[tokio::test]
async fn a_grouped_run_without_a_load_clock_is_an_error() {
    let tick = super::RunOptions {
        arrival: ArrivalProfile::Tick,
        datagram_group: 12,
        ..run_options()
    };
    let reconnect = super::RunOptions {
        mode: ClientMode::Reconnect,
        datagram_group: 12,
        ..run_options()
    };
    for options in [tick, reconnect] {
        let outcome = tokio::time::timeout(Duration::from_secs(5), super::run(options))
            .await
            .expect("a grouped run started without its load clock");
        assert_eq!(
            outcome.expect_err("no clock").to_string(),
            "--datagram-group: no load clock started"
        );
    }
}
