use super::latency_probe::monotonic_ns;
use super::*;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::{Duration, Instant};
use wtransport::Endpoint;

pub(super) async fn run(options: RunOptions<'_>) -> Result<(), Box<dyn std::error::Error>> {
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
    let counters = Arc::new(Counters::default());
    let latency = latency_stamp.then(|| Arc::new(LatencyProbe::default()));
    // One anchor for the whole run, captured before any session exists. In tick
    // mode every session lands on this same grid — that is the thundering herd.
    // In uniform mode each session is phase-offset off it, so arrivals spread.
    let anchor = Instant::now();
    let anchor_ns = monotonic_ns();
    let (period_ns, burst) = match arrival {
        // A per-datagram timer cannot outrun the OS timer wheel: asking tokio
        // for a 0.9 ms period on a ~1 ms granularity clock silently halves the
        // offered rate. So the uniform arm keeps its period at or above
        // MIN_UNIFORM_PERIOD_NS and sends the smallest whole burst that still
        // hits the requested rate exactly. Below ~500/s/session that is one
        // datagram per wake, exactly as before; above it the arm becomes
        // mildly bursty (at most a handful of datagrams), which is disclosed
        // rather than hidden — and sessions stay phase-staggered, so aggregate
        // arrivals remain spread.
        ArrivalProfile::Uniform if datagrams_per_sec > 0 => {
            // The floor applies to latency runs only. Every other caller keeps
            // the historical one-datagram-per-wake shape, because changing the
            // arrival process of an existing gate would silently invalidate
            // comparisons against every stamp already taken with it.
            let min_period_ns = if latency_stamp {
                MIN_UNIFORM_PERIOD_NS
            } else {
                1
            };
            let burst = (datagrams_per_sec * min_period_ns)
                .div_ceil(1_000_000_000)
                .max(1);
            ((burst * 1_000_000_000 / datagrams_per_sec).max(1), burst)
        }
        ArrivalProfile::Uniform => (3_600_000_000_000, 1),
        ArrivalProfile::Tick => (
            (1_000_000_000 / tick_hz.max(1)).max(1),
            (datagrams_per_sec as f64 / tick_hz.max(1) as f64)
                .round()
                .max(1.0) as u64,
        ),
    };
    let effective_rate = burst as f64 * (1e9 / period_ns.max(1) as f64);

    match mode {
        ClientMode::Load => {
            let driver = (arrival == ArrivalProfile::Uniform
                && !latency_stamp
                && payload_bytes == 0
                && datagrams_per_sec >= 1000)
                .then(|| deadline::Driver::start(num_sessions, counters.clone()))
                .transpose()?;
            let mut handles = Vec::with_capacity(num_sessions);
            for i in 0..num_sessions {
                let url = url.to_string();
                let endpoint = Arc::clone(&endpoint);
                let counters = Arc::clone(&counters);
                let latency = latency.clone();
                let clock = driver.as_ref().map(|driver| driver.clock(i));
                // Uniform spreads sessions evenly across one send period; tick
                // deliberately does not.
                let phase_ns = match arrival {
                    ArrivalProfile::Uniform if num_sessions > 0 => {
                        period_ns * i as u64 / num_sessions as u64
                    }
                    _ => 0,
                };
                if i > 0 {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
                let handle = tokio::spawn(async move {
                    match endpoint.connect(&url).await {
                        Ok(conn) => {
                            counters.sessions_ok.fetch_add(1, Ordering::Relaxed);
                            if !skip_probes {
                                run_probe_suite(&conn, counters.as_ref()).await;
                            }
                            // Keep earlier connections from saturating the server during later handshakes.
                            if !ramp.is_zero() {
                                tokio::time::sleep_until((anchor + ramp).into()).await;
                            }
                            run_session(
                                conn,
                                duration,
                                SessionLoad {
                                    clock,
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
            wait_for_handles(handles).await;
            if let Some(driver) = driver {
                driver.finish()?;
            }
        }
        ClientMode::Reconnect => {
            let deadline = Instant::now() + duration;
            let mut handles = Vec::with_capacity(num_sessions);
            for i in 0..num_sessions {
                let url = url.to_string();
                let endpoint = Arc::clone(&endpoint);
                let counters = Arc::clone(&counters);
                if i > 0 {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
                let handle = tokio::spawn(async move {
                    run_reconnect_worker(endpoint, url, deadline, reconnect_hold, counters).await;
                });
                handles.push(handle);
            }
            wait_for_handles(handles).await;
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
    println!(
        "load-client: skipped ticks={}",
        counters.skipped.load(Ordering::Relaxed)
    );
    println!(
        "load-client: clock expired={} late={} maxLagNs={}",
        counters.expired.load(Ordering::Relaxed),
        counters.late_sends.load(Ordering::Relaxed),
        counters.max_lag_ns.load(Ordering::Relaxed)
    );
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
        // Serialized only after `wait_for_handles`, which either joins every
        // session task or aborts it and awaits the abort. Nothing is recording
        // by the time these histograms are read; `recordedTotal` in the output
        // is what proves it rather than what assumes it.
        println!(
            "load-client: latency-json {}",
            probe.to_json(arrival, effective_rate)
        );
    }

    let pass = ok > 0
        && err <= budgets.max_session_errors
        && dg_err <= budgets.max_datagram_errors
        && st_err <= budgets.max_stream_errors;
    if pass {
        println!("load-client: PASS");
    } else {
        println!("load-client: FAIL (errors present or no successful sessions)");
        std::process::exit(1);
    }

    Ok(())
}

async fn wait_for_handles(handles: Vec<tokio::task::JoinHandle<()>>) {
    let join_deadline = Instant::now() + JOIN_TIMEOUT;
    while Instant::now() < join_deadline {
        if handles.iter().all(|h| h.is_finished()) {
            break;
        }
        tokio::time::sleep(JOIN_POLL_INTERVAL).await;
    }

    if handles.iter().any(|h| !h.is_finished()) {
        eprintln!("load-client: warning: task join timed out; aborting remaining tasks");
        for h in &handles {
            if !h.is_finished() {
                h.abort();
            }
        }
    }

    for h in handles {
        let _ = tokio::time::timeout(JOIN_ABORT_WAIT, h).await;
    }
}

async fn run_reconnect_worker(
    endpoint: Arc<Endpoint<wtransport::endpoint::endpoint_side::Client>>,
    url: String,
    deadline: Instant,
    reconnect_hold: Duration,
    counters: Arc<Counters>,
) {
    let mut successful_connects = 0u64;

    while Instant::now() < deadline {
        match endpoint.connect(&url).await {
            Ok(conn) => {
                counters.sessions_ok.fetch_add(1, Ordering::Relaxed);
                if successful_connects > 0 {
                    counters.reconnects_ok.fetch_add(1, Ordering::Relaxed);
                }
                successful_connects = successful_connects.saturating_add(1);
                run_probe_suite(&conn, counters.as_ref()).await;
                let remaining = deadline.saturating_duration_since(Instant::now());
                let hold = reconnect_hold.min(remaining);
                if !hold.is_zero() {
                    tokio::time::sleep(hold).await;
                }
                conn.close(0u32.into(), b"reconnect churn cycle complete");
                let _ = tokio::time::timeout(CLOSE_TIMEOUT, conn.closed()).await;
            }
            Err(e) => {
                counters.sessions_err.fetch_add(1, Ordering::Relaxed);
                eprintln!("load-client: reconnect connect failed: {e}");
                let backoff =
                    RECONNECT_ERROR_BACKOFF.min(deadline.saturating_duration_since(Instant::now()));
                if !backoff.is_zero() {
                    tokio::time::sleep(backoff).await;
                }
            }
        }
    }
}
