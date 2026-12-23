//! WebTransport load client. Connects to a server and generates datagram + stream load.
//! Used by tools/load for CI and soak tests.

#![expect(
    clippy::print_stdout,
    clippy::print_stderr,
    reason = "CLI output is the tool's interface; tests/stdout_contract.rs pins which stream each line uses"
)]

#[path = "load_client/close_outcome.rs"]
mod close_outcome;
#[path = "load_client/config.rs"]
mod config;
#[path = "load_client/deadline.rs"]
mod deadline;
#[path = "load_client/join_diagnostics.rs"]
mod join_diagnostics;
#[path = "load_client/pacing.rs"]
mod pacing;
#[path = "load_client/probes.rs"]
mod probes;
#[path = "load_client/reap.rs"]
mod reap;
#[path = "load_client/reconnect.rs"]
mod reconnect;
#[path = "load_client/run.rs"]
mod run;
#[path = "load_client/schedule_diagnostics.rs"]
mod schedule_diagnostics;
#[path = "load_client/session.rs"]
mod session;
#[path = "load_client/session_admission.rs"]
mod session_admission;
#[path = "load_client/session_load.rs"]
mod session_load;
#[path = "load_client/session_receive.rs"]
mod session_receive;
#[path = "load_client/socket.rs"]
mod socket;
#[path = "load_client/stats.rs"]
mod stats;
#[path = "load_client/stream_deadline.rs"]
mod stream_deadline;
#[path = "load_client/stream_timer.rs"]
mod stream_timer;
#[cfg(test)]
#[path = "load_client_tests.rs"]
mod tests;

use config::*;
use pacing::*;
use probes::*;
use reference::latency_probe::{self, STAMP_BYTES};
use run::*;
use session::*;
#[cfg(test)]
use session_admission::count_refused_after_accept;
use stats::*;
use std::time::Duration;

/// The command line, as parsed and checked.
#[derive(Debug)]
struct Cli {
    mode: ClientMode,
    url: String,
    sessions: usize,
    ramp: Duration,
    duration_secs: u64,
    datagrams_per_sec: u64,
    streams_per_sec: u64,
    max_session_errors: u64,
    max_datagram_errors: u64,
    max_stream_errors: u64,
    reconnect_hold_ms: u64,
    skip_probes: bool,
    payload_bytes: usize,
    arrival: ArrivalProfile,
    tick_hz: u64,
    latency_stamp: bool,
    datagram_group: u64,
}

/// The stream timer's period is a whole number of nanoseconds.
const MAX_STREAMS_PER_SEC: u64 = 1_000_000_000;

fn parse_args(mut args: impl Iterator<Item = String>) -> Result<Cli, Box<dyn std::error::Error>> {
    let mut mode = ClientMode::Load;
    let mut url = DEFAULT_URL.to_string();
    let mut sessions = DEFAULT_SESSIONS;
    let mut ramp = Duration::ZERO;
    let mut duration_secs = DEFAULT_DURATION_SECS;
    let mut datagrams_per_sec = DEFAULT_DATAGRAMS_PER_SEC;
    let mut streams_per_sec = DEFAULT_STREAMS_PER_SEC;
    let mut max_session_errors = DEFAULT_MAX_SESSION_ERRORS;
    let mut max_datagram_errors = DEFAULT_MAX_DATAGRAM_ERRORS;
    let mut max_stream_errors = DEFAULT_MAX_STREAM_ERRORS;
    let mut reconnect_hold_ms = DEFAULT_RECONNECT_HOLD_MS;
    let mut skip_probes = false;
    let mut payload_bytes = DEFAULT_PAYLOAD_BYTES;
    let mut arrival = ArrivalProfile::Uniform;
    let mut tick_hz = DEFAULT_TICK_HZ;
    let mut latency_stamp = false;
    let mut datagram_group = 1;

    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--mode" => mode = parse_client_mode(args.next().as_deref()),
            "--url" => url = args.next().unwrap_or_else(|| DEFAULT_URL.to_string()),
            "--sessions" => {
                sessions = parse_or_default("--sessions", args.next(), DEFAULT_SESSIONS)
            }
            "--ramp-ms" => {
                let ms = args.next().ok_or("missing --ramp-ms")?.parse::<u64>()?;
                if ms > 20_000 {
                    return Err("--ramp-ms exceeds 20000".into());
                }
                ramp = Duration::from_millis(ms);
            }
            "--duration" => {
                duration_secs = parse_or_default("--duration", args.next(), DEFAULT_DURATION_SECS)
            }
            "--datagrams-per-sec" => {
                datagrams_per_sec = parse_or_default(
                    "--datagrams-per-sec",
                    args.next(),
                    DEFAULT_DATAGRAMS_PER_SEC,
                )
            }
            "--streams-per-sec" => {
                streams_per_sec =
                    parse_or_default("--streams-per-sec", args.next(), DEFAULT_STREAMS_PER_SEC);
                // A faster rate rounds the stream timer's period to zero.
                if streams_per_sec > MAX_STREAMS_PER_SEC {
                    return Err(format!("--streams-per-sec exceeds {MAX_STREAMS_PER_SEC}").into());
                }
            }
            "--max-session-errors" => {
                max_session_errors = parse_or_default(
                    "--max-session-errors",
                    args.next(),
                    DEFAULT_MAX_SESSION_ERRORS,
                )
            }
            "--max-datagram-errors" => {
                max_datagram_errors = parse_or_default(
                    "--max-datagram-errors",
                    args.next(),
                    DEFAULT_MAX_DATAGRAM_ERRORS,
                )
            }
            "--max-stream-errors" => {
                max_stream_errors = parse_or_default(
                    "--max-stream-errors",
                    args.next(),
                    DEFAULT_MAX_STREAM_ERRORS,
                )
            }
            "--hold-ms" => {
                reconnect_hold_ms =
                    parse_or_default("--hold-ms", args.next(), DEFAULT_RECONNECT_HOLD_MS)
            }
            "--skip-probes" => skip_probes = true,
            "--payload-bytes" => {
                payload_bytes =
                    parse_or_default("--payload-bytes", args.next(), DEFAULT_PAYLOAD_BYTES)
            }
            "--arrival" => arrival = parse_arrival_profile(args.next().as_deref()),
            "--tick-hz" => tick_hz = parse_or_default("--tick-hz", args.next(), DEFAULT_TICK_HZ),
            "--latency-stamp" => latency_stamp = true,
            "--datagram-group" => {
                let group = args.next().ok_or("missing --datagram-group")?;
                datagram_group = group.parse::<u64>()?;
                if !(1..=64).contains(&datagram_group) {
                    return Err("--datagram-group must be 1 to 64".into());
                }
            }
            other => return Err(format!("load-client: unknown flag {other}").into()),
        }
    }

    if latency_stamp && payload_bytes < STAMP_BYTES {
        return Err(format!(
            "--latency-stamp needs --payload-bytes >= {STAMP_BYTES}, got {payload_bytes}"
        )
        .into());
    }
    if arrival == ArrivalProfile::Tick && tick_hz == 0 {
        return Err("--arrival tick needs --tick-hz > 0".into());
    }

    let cli = Cli {
        mode,
        url,
        sessions,
        ramp,
        duration_secs,
        datagrams_per_sec,
        streams_per_sec,
        max_session_errors,
        max_datagram_errors,
        max_stream_errors,
        reconnect_hold_ms,
        skip_probes,
        payload_bytes,
        arrival,
        tick_hz,
        latency_stamp,
        datagram_group,
    };
    let diagnostics = std::env::var_os("LOAD_SCHEDULE_DIAGNOSTICS").is_some();
    check_datagram_group(&cli, diagnostics)?;
    Ok(cli)
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let Cli {
        mode,
        url,
        sessions,
        ramp,
        duration_secs,
        datagrams_per_sec,
        streams_per_sec,
        max_session_errors,
        max_datagram_errors,
        max_stream_errors,
        reconnect_hold_ms,
        skip_probes,
        payload_bytes,
        arrival,
        tick_hz,
        latency_stamp,
        datagram_group,
    } = parse_args(std::env::args().skip(1))?;

    println!(
        "load-client: arrival={} tick_hz={} latency_stamp={}",
        arrival.as_str(),
        tick_hz,
        latency_stamp
    );
    println!(
        "load-client: mode={} url={} sessions={} duration={}s datagrams/s={} streams/s={} payload_bytes={} hold_ms={} skip_probes={} budgets(session={}, datagram={}, stream={})",
        mode.as_str(),
        url,
        sessions,
        duration_secs,
        datagrams_per_sec,
        streams_per_sec,
        payload_bytes,
        reconnect_hold_ms,
        skip_probes,
        max_session_errors,
        max_datagram_errors,
        max_stream_errors
    );

    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;

    rt.block_on(run(RunOptions {
        mode,
        url: &url,
        num_sessions: sessions,
        ramp,
        duration: Duration::from_secs(duration_secs),
        datagrams_per_sec,
        streams_per_sec,
        reconnect_hold: Duration::from_millis(reconnect_hold_ms),
        skip_probes,
        payload_bytes,
        arrival,
        tick_hz,
        latency_stamp,
        datagram_group,
        budgets: ErrorBudgets {
            max_session_errors,
            max_datagram_errors,
            max_stream_errors,
        },
    }))
}
