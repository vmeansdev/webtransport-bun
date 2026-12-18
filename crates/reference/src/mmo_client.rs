//! G6's MMO realm generator: a realm of players, a raid publisher, a raid
//! audience, and the reconnect storm.
//!
//! Companion to `tools/load/bench-g6.ts`; the ladder, the clauses and every
//! falsifier are in `docs/research/preregistrations/gate-g6-mmo.md`. This binary
//! offers load and measures the client half; it decides nothing.
//!
//! Three roles, because the fan-out arm needs three processes (ticket 14's
//! registered shape — an in-process publisher is how the retracted run produced
//! a 9–31 µs "ingest" path that never contained a network):
//!
//! * `realm`           — N players. Movement upstream at `--move-interval-ms`,
//!   every `--action-every`-th tick flagged `ACTION`, and a
//!   sink for the server's snapshot and ack classes. The
//!   ack's reflected token is what makes the round trip
//!   measurable on **one** clock, which is the only kind of
//!   latency statement an off-box generator can make.
//! * `publisher` — one raid event source.
//! * `raid-subscriber` — the 40 raid members, receive-only.
//!
//! The storm is here rather than in the harness for the reason ticket 30 gives:
//! the client is where a severed connection and its retry live. What the harness
//! must never do is *infer* the accept rate from this process's pacing — the
//! four-axes retraction showed `acceptsPerSec × mean accept latency ≈ 500` was
//! Little's law on this generator's own permit pool at every rung. So the storm
//! reconnects with **no permit pool at all** (`--storm-concurrency 0`), and the
//! accept series the gate reads is the server's own.

// Shared with the other load binaries so both ends of a stamp are one
// implementation. This binary writes v3 upstream and reads v3 downstream, so
// unlike `scale_client` it uses both halves.
#[allow(
    dead_code,
    reason = "each binary compiles this shared module and uses a different subset of it"
)]
mod g6_protocol;
mod g6_sharding;
#[allow(
    dead_code,
    reason = "each binary compiles this shared module and uses a different subset of it"
)]
mod latency_probe;
mod receiver_diagnostic;

#[path = "mmo_client/args.rs"]
mod args;
#[path = "mmo_client/config.rs"]
mod config;
#[path = "mmo_client/endpoints.rs"]
mod endpoints;
#[path = "mmo_client/host_udp.rs"]
mod host_udp;
#[path = "mmo_client/options.rs"]
mod options;
#[path = "mmo_client/phase_barrier.rs"]
mod phase_barrier;
#[cfg(test)]
#[path = "mmo_client_phase_barrier_tests.rs"]
mod phase_barrier_naming_tests;
#[path = "mmo_client/process.rs"]
mod process;
#[path = "mmo_client/recording.rs"]
mod recording;
#[path = "mmo_client/reports.rs"]
mod reports;
#[path = "mmo_client/run.rs"]
mod run;
#[path = "mmo_client/run_connect.rs"]
mod run_connect;
#[path = "mmo_client/run_phases.rs"]
mod run_phases;
#[path = "mmo_client/run_report.rs"]
mod run_report;
#[path = "mmo_client/schedule.rs"]
mod schedule;
#[path = "mmo_client/session.rs"]
mod session;
#[path = "mmo_client/session_drive.rs"]
mod session_drive;
#[path = "mmo_client/session_storm.rs"]
mod session_storm;
#[path = "mmo_client/shared.rs"]
mod shared;
#[path = "mmo_client/stats.rs"]
mod stats;
#[cfg(test)]
#[path = "mmo_client_tests.rs"]
mod tests;
/// macOS thread QoS for the generator. There is no CPU pinning on macOS; the
/// QoS class is what decides P-core versus E-core eligibility and service
/// order. `MMO_CLIENT_QOS=user-interactive|user-initiated` raises every
/// runtime thread (and the main thread) from the default class; the class
/// each thread actually got is read back and disclosed in the report so a
/// cell can prove it was applied. Elsewhere the knob is disclosed as
/// unsupported and nothing changes.
#[path = "mmo_client/thread_qos.rs"]
mod thread_qos;
#[path = "mmo_client/validation.rs"]
mod validation;

use args::*;
use config::*;
use endpoints::*;
use host_udp::*;
use options::*;
use phase_barrier::*;
use process::*;
use recording::*;
use reports::*;
use run::*;
use run_connect::*;
use run_phases::*;
use run_report::*;
use schedule::*;
use session::*;
use shared::*;
use stats::*;
use validation::*;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    if let Err(error) = thread_qos::init(std::env::var("MMO_CLIENT_QOS").ok().as_deref()) {
        eprintln!("{error}");
        std::process::exit(2);
    }
    // Before anything spawns: the main thread's class is inherited by
    // threads created without an explicit attribute.
    thread_qos::apply_self();
    let mut options = parse_args()?;
    // The channel owns diagnostic configuration; session option clones must not
    // allocate a token per offered connection.
    let diagnostic_config = std::mem::take(&mut options.receiver_diagnostic);
    let diagnostic =
        receiver_diagnostic::Diagnostic::open(&diagnostic_config, options.storm_cohort > 0)?;
    let active_workload_sessions = options.driving_sessions;
    let pre_registration_sha256 =
        validate_pre_registration_sha256(options.pre_registration_sha256.as_deref())?;
    let started_at_iso = validate_started_at(options.started_at.as_deref())?;
    println!(
        "mmo-client: role={} url={} sessions={} activeSessions={} endpoints={} interval={}ms actionEvery={} payload={}B steady={}s drain={}ms storm={}@{}s window={}s concurrency={} stagger={}",
        options.role.as_str(),
        options.url,
        options.sessions,
        active_workload_sessions,
        options.endpoints,
        options.send_interval.as_millis(),
        options.action_every,
        options.payload_bytes,
        options.steady.as_secs(),
        options.drain.as_millis(),
        options.storm_cohort,
        options.steady.as_secs(),
        options.storm_window.as_secs(),
        options.storm_concurrency,
        options.stagger_sends,
    );
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        // Every worker sets its own class: tokio's workers are created with
        // explicit attributes, so they do not inherit the main thread's.
        .on_thread_start(thread_qos::apply_self)
        .build()?;
    rt.block_on(run(
        options,
        pre_registration_sha256,
        started_at_iso,
        diagnostic,
    ))
}
