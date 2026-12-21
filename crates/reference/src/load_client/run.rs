use super::latency_probe::monotonic_ns;
use super::reconnect::run_reconnect_worker;
use super::*;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};
use wtransport::Endpoint;

// The reaper lives in its own module; the re-export preserves run::reap.
pub(super) use super::reap::reap;

pub(super) async fn run(options: RunOptions<'_>) -> Result<(), Box<dyn std::error::Error>> {
    let counters = Arc::new(Counters::for_run());
    if counters.diagnostics.is_some() {
        super::schedule_diagnostics::validate(
            &options,
            std::env::var_os("LOAD_READER_TOKEN").is_some(),
        )?;
    }
    let RunOptions {
        mode,
        url,
        num_sessions,
        ramp,
        duration,
        datagrams_per_sec,
        streams_per_sec,
        reconnect_hold,
        skip_probes,
        payload_bytes,
        arrival,
        tick_hz,
        latency_stamp,
        budgets,
    } = options;
    let config = super::socket::client_config();
    let endpoint = Arc::new(Endpoint::client(config)?);
    let latency = latency_stamp.then(|| Arc::new(LatencyProbe::default()));
    // One anchor for the whole run, captured before any session exists. In tick
    // mode every session lands on this same grid — that is the thundering herd.
    // In uniform mode each session is phase-offset off it, so arrivals spread.
    let anchor = Instant::now();
    // Reserve close, drain, 500 ms refusal classification and 500 ms scheduling slack.
    let stream_deadline = anchor + ramp + duration + JOIN_TIMEOUT
        - CLOSE_TIMEOUT
        - LOAD_DRAIN_GRACE
        - Duration::from_secs(1);
    let anchor_ns = monotonic_ns();
    // One bounded join-diagnostic record per producer task when opted in;
    // record order matches handle order so the reaper can align them.
    let join = join_diagnostics::JoinTasks::from_env(num_sessions);
    let (period_ns, burst) = arrival_grid(arrival, datagrams_per_sec, tick_hz, latency_stamp);
    let effective_rate = burst as f64 * (1e9 / period_ns.max(1) as f64);

    match mode {
        ClientMode::Load => {
            let driver = deadline::eligible(
                arrival,
                latency_stamp,
                payload_bytes,
                datagrams_per_sec,
                streams_per_sec,
            )
            .then(|| deadline::Driver::start(num_sessions, counters.clone()))
            .transpose()?;
            let mut handles = Vec::with_capacity(num_sessions);
            for i in 0..num_sessions {
                let url = url.to_string();
                let endpoint = Arc::clone(&endpoint);
                let counters = Arc::clone(&counters);
                let latency = latency.clone();
                let clock = driver.as_ref().map(|driver| driver.clock(i));
                let record = join.as_ref().and_then(|tasks| tasks.get(i));
                // Inside `0..num_sessions`, so `num_sessions > 0`.
                let phase_ns = arrival.offset_ns(period_ns, i, num_sessions);
                if i > 0 {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
                let handle = tokio::spawn(async move {
                    if let Some(record) = &record {
                        record.mark(join_diagnostics::LAUNCH);
                        record.mark(join_diagnostics::CONNECT);
                    }
                    if let Some(stats) = &counters.soak {
                        stats.sessions.fetch_add(1, Ordering::Relaxed);
                    }
                    let Some(result) = super::stream_deadline::connect(
                        stream_deadline,
                        &counters,
                        endpoint.connect(&url),
                    )
                    .await
                    else {
                        return;
                    };
                    match result {
                        Ok(conn) => {
                            counters.sessions_ok.fetch_add(1, Ordering::Relaxed);
                            if let Some(record) = &record {
                                record.mark(join_diagnostics::CONNECT_READY);
                            }
                            if !skip_probes {
                                run_probe_suite(&conn, counters.as_ref(), record.as_deref()).await;
                            }
                            // Keep earlier connections from saturating the server during later handshakes.
                            if !ramp.is_zero() {
                                if let Some(record) = &record {
                                    record.mark(join_diagnostics::RAMP);
                                }
                                tokio::time::sleep_until((anchor + ramp).into()).await;
                            }
                            run_session(
                                conn,
                                duration,
                                SessionLoad {
                                    stream_deadline,
                                    diagnostic_index: i,
                                    clock,
                                    datagrams_per_sec,
                                    stream_phase: if !ramp.is_zero() && streams_per_sec > 0 {
                                        Duration::from_nanos(
                                            (1_000_000_000 / streams_per_sec) * i as u64
                                                / num_sessions as u64,
                                        )
                                    } else {
                                        Duration::ZERO
                                    },
                                    reader: std::env::var("LOAD_READER_TOKEN")
                                        .ok()
                                        .filter(|s| {
                                            !s.is_empty()
                                                && skip_probes
                                                && datagrams_per_sec > 0
                                                && payload_bytes == 0
                                        })
                                        .map(|s| format!("{s}:{i}")),
                                    schedule: DatagramSchedule {
                                        anchor: anchor + Duration::from_nanos(phase_ns),
                                        anchor_ns: anchor_ns + phase_ns,
                                        period_ns,
                                        burst,
                                        index: 1,
                                    },
                                    streams_per_sec,
                                    payload_bytes,
                                    latency,
                                    join: record,
                                },
                                counters.as_ref(),
                            )
                            .await;
                        }
                        Err(e) => {
                            counters.sessions_err.fetch_add(1, Ordering::Relaxed);
                            eprintln!("load-client: session connect failed: {e}");
                        }
                    }
                });
                handles.push(handle);
            }
            if !ramp.is_zero() {
                tokio::time::sleep_until((anchor + ramp).into()).await;
            }
            tokio::time::sleep(duration).await;
            let joined = wait_for_handles(handles, join.as_deref()).await;
            // Cleanup always runs, but a failed join stays primary: neither
            // driver.finish nor the schedule diagnostics write may mask it.
            let mut cleanup: Option<String> = None;
            if let Some(driver) = driver
                && let Err(e) = driver.finish()
            {
                cleanup = Some(format!("load-client: deadline finish failed: {e}"));
            }
            if let Some(diagnostics) = &counters.diagnostics
                && let Err(e) = diagnostics.write(num_sessions, &counters)
            {
                cleanup = Some(match cleanup.take() {
                    Some(existing) => format!("{existing}; {e}"),
                    None => format!("load-client: {e}"),
                });
            }
            match (joined, cleanup) {
                (Err(e), Some(c)) => {
                    return Err(join_diagnostics::join_failure_message(
                        format!("{e} | cleanup: {c}"),
                        &counters,
                        join.as_ref(),
                    )
                    .into());
                }
                (Err(e), None) => {
                    return Err(join_diagnostics::join_failure_message(
                        e,
                        &counters,
                        join.as_ref(),
                    )
                    .into());
                }
                (Ok(()), Some(c)) => return Err(c.into()),
                (Ok(()), None) => {}
            }
        }
        ClientMode::Reconnect => {
            let deadline = Instant::now() + duration;
            let mut handles = Vec::with_capacity(num_sessions);
            for i in 0..num_sessions {
                let url = url.to_string();
                let endpoint = Arc::clone(&endpoint);
                let counters = Arc::clone(&counters);
                let record = join.as_ref().and_then(|tasks| tasks.get(i));
                if i > 0 {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
                let handle = tokio::spawn(async move {
                    run_reconnect_worker(endpoint, url, deadline, reconnect_hold, counters, record)
                        .await;
                });
                handles.push(handle);
            }
            finish_reconnect(handles, deadline.into(), join.as_deref()).await?;
        }
    }

    // Don't call endpoint.close() — wtransport panics if connections are still alive.

    let ok = counters.sessions_ok.load(Ordering::Relaxed);
    let err = counters.sessions_err.load(Ordering::Relaxed);
    let dg_sent = counters.datagrams_sent.load(Ordering::Relaxed);
    let dg_err = counters.datagrams_err.load(Ordering::Relaxed);
    let st_open = counters.streams_opened.load(Ordering::Relaxed);
    let st_err = counters.streams_err.load(Ordering::Relaxed);

    println!(
        "load-client: summary {}",
        load_summary_json(mode, counters.as_ref())
    );
    println!("load-client: sessions ok={} err={}", ok, err);
    counters.print_timing();
    println!("load-client: datagrams sent={} err={}", dg_sent, dg_err);
    println!(
        "load-client: datagrams received={} bytes tx={} rx={}",
        counters.datagrams_received.load(Ordering::Relaxed),
        counters.datagram_bytes_sent.load(Ordering::Relaxed),
        counters.datagram_bytes_received.load(Ordering::Relaxed)
    );
    println!("load-client: streams opened={} err={}", st_open, st_err);
    println!(
        "load-client: load streams opened={}",
        counters.load_streams_opened.load(Ordering::Relaxed)
    );
    if let Some(probe) = latency.as_ref() {
        // A failed producer join returns before serialization.
        println!(
            "load-client: latency-json {}",
            probe.to_json(arrival, effective_rate)
        );
    }

    if let Some(stats) = &counters.soak {
        println!("{}", stats.report());
    }
    let pass = super::stream_deadline::within_budget(&counters)
        && ok > 0
        && err <= budgets.max_session_errors
        && dg_err <= budgets.max_datagram_errors
        && st_err <= budgets.max_stream_errors;
    if pass {
        println!("load-client: PASS");
    } else {
        println!("load-client: FAIL (errors present or no successful sessions)");
        #[expect(
            clippy::exit,
            reason = "FAIL is a verdict, not a run error: the report is complete, and main's Err path would add a misleading Error: line"
        )]
        std::process::exit(1);
    }

    Ok(())
}

// The join budget starts after the shared workload window, including ramp.
async fn finish_reconnect(
    handles: Vec<tokio::task::JoinHandle<()>>,
    deadline: tokio::time::Instant,
    join: Option<&join_diagnostics::JoinTasks>,
) -> Result<(), String> {
    tokio::time::sleep_until(deadline).await;
    wait_for_handles(handles, join).await
}

async fn wait_for_handles(
    handles: Vec<tokio::task::JoinHandle<()>>,
    join: Option<&join_diagnostics::JoinTasks>,
) -> Result<(), String> {
    reap(handles, JOIN_TIMEOUT, JOIN_ABORT_WAIT, join).await
}

#[cfg(test)]
#[path = "join_tests.rs"]
mod join_tests;
