use super::*;
use crate::g6_sharding::DcidRng;
use crate::latency_probe::monotonic_ns;
use std::net::SocketAddr;
use std::sync::Arc;
use tokio::sync::{watch, Semaphore};

pub(super) struct RunSetup {
    pub(super) active_workload_sessions: usize,
    pub(super) endpoints: Vec<Arc<ClientEndpoint>>,
    pub(super) distinct_source_ips: usize,
    pub(super) source_addresses: Vec<SocketAddr>,
    pub(super) shared: Arc<Shared>,
    pub(super) permits: Arc<Semaphore>,
    pub(super) storm_permits: Arc<Semaphore>,
    pub(super) phase_tx: watch::Sender<(u8, tokio::time::Instant)>,
    pub(super) phase_rx: watch::Receiver<(u8, tokio::time::Instant)>,
    pub(super) host_udp_samples: HostUdpSamples,
}

async fn start_run(
    options: &Options,
    diagnostic: &mut receiver_diagnostic::Diagnostic,
) -> Result<RunSetup, Box<dyn std::error::Error>> {
    spawn_rss_guard();
    let active_workload_sessions =
        validate_active_workload_sessions(options.sessions, options.active_workload_sessions)?;
    let EndpointPool {
        endpoints,
        distinct_source_ips,
        source_addresses,
    } = build_endpoints(
        options.endpoints,
        options.bind_default,
        options.fixed_source_port_base,
        options.dcid_plan().map(|plan| {
            g6_sharding::provider(plan, Arc::new(DcidRng::from_entropy()), monotonic_ns)
        }),
    )?;
    diagnostic.start(&source_addresses).await?;
    let shared = Arc::new(Shared::with_shards(
        options.sessions,
        options.shard_count.unwrap_or(0) as usize,
    ));
    let permits = Arc::new(Semaphore::new(options.connect_concurrency));
    // Zero means no pool. `Semaphore::new(usize::MAX >> 3)` is tokio's own
    // effectively-unbounded value; using it rather than skipping the acquire
    // keeps one code path, so the storm cannot accidentally take a different
    // one from the connect phase.
    let storm_permits = Arc::new(Semaphore::new(if options.storm_concurrency == 0 {
        Semaphore::MAX_PERMITS
    } else {
        options.storm_concurrency
    }));
    // The channel carries the flip instant beside the phase so every session
    // opens its send window on the driver's clock, not on its own wake-up
    // time: a late wake shows up as honest first-tick lag and skipped ticks
    // instead of silently shrinking the session's offered denominator.
    let (phase_tx, phase_rx) = watch::channel((PHASE_CONNECT, tokio::time::Instant::now()));

    let host_udp_samples = HostUdpSamples {
        connect: options.diagnostic_host_udp.then(sample_host_udp).flatten(),
        ..HostUdpSamples::default()
    };
    Ok(RunSetup {
        active_workload_sessions,
        endpoints,
        distinct_source_ips,
        source_addresses,
        shared,
        permits,
        storm_permits,
        phase_tx,
        phase_rx,
        host_udp_samples,
    })
}

pub(super) async fn run(
    options: Options,
    pre_registration_sha256: String,
    started_at_iso: String,
    mut diagnostic: receiver_diagnostic::Diagnostic,
) -> Result<(), Box<dyn std::error::Error>> {
    let mut setup = start_run(&options, &mut diagnostic).await?;
    let mut connect = connect_phase(&options, &setup, &mut diagnostic).await?;
    let steady = steady_phase(&options, &mut setup, &mut diagnostic).await?;
    let (storm_ran, anchored) = storm_phase(&options, &setup, &mut diagnostic).await?;
    let idle = idle_phase(&options, &mut setup, &mut diagnostic).await?;
    stop_phase(&setup, &mut connect.handles, &mut diagnostic).await?;

    let json = ReportInputs {
        options: &options,
        setup: &setup,
        started_at_iso: &started_at_iso,
        pre_registration_sha256: &pre_registration_sha256,
        connect: &connect,
        steady: &steady,
        idle: &idle,
        anchored: &anchored,
        storm_ran,
    }
    .to_json();

    if let Some(path) = &options.json_out {
        std::fs::write(path, format!("{json}\n"))?;
    }
    println!("mmo-client: json {json}");
    diagnostic.end()?;
    Ok(())
}
