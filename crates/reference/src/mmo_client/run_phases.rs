use super::*;
use crate::latency_probe::monotonic_ns;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};
use tokio::task::JoinHandle;

pub(super) struct SteadyReadings {
    pub(super) quic_after_connect: QuicTap,
    pub(super) quic_before_steady: QuicTap,
    pub(super) cpu_before_steady: Option<f64>,
    pub(super) rss_before_steady: Option<f64>,
    pub(super) phase_barrier: Option<PhaseBarrierProof>,
    pub(super) shards_at_steady: Option<Vec<i64>>,
    pub(super) quic_after_steady: QuicTap,
    pub(super) cpu_after_steady: Option<f64>,
    pub(super) rss_after_steady: Option<f64>,
}

pub(super) struct IdleReadings {
    pub(super) shards_at_idle: Option<Vec<i64>>,
    pub(super) quic_after_drive: QuicTap,
    pub(super) cpu_after_drive: Option<f64>,
    pub(super) rss_drive: Option<f64>,
    pub(super) cpu_after_idle: Option<f64>,
    pub(super) rss_idle: Option<f64>,
}

pub(super) async fn steady_phase(
    options: &Options,
    setup: &mut RunSetup,
    diagnostic: &mut receiver_diagnostic::Diagnostic,
) -> Result<SteadyReadings, Box<dyn std::error::Error>> {
    let shared = &setup.shared;
    let phase_tx = &setup.phase_tx;
    let host_udp_samples = &mut setup.host_udp_samples;
    let quic_after_connect = sample_quic(&shared.registry);
    let quic_before_steady = sample_quic(&shared.registry);
    let cpu_before_steady = self_cpu_ms();
    let rss_before_steady = self_rss_mb();
    let mut phase_barrier = match &options.phase_barrier {
        Some(barrier) => Some(wait_for_phase_barrier(barrier, None).await?),
        None => None,
    };
    if let Some(proof) = phase_barrier.as_mut() {
        proof.steady_enter_unix_ms = unix_now_ms()?;
        proof.steady_enter_monotonic_ns = monotonic_ns();
    }
    let shards_at_steady = shared.shard_live_snapshot();
    host_udp_samples.steady = options.diagnostic_host_udp.then(sample_host_udp).flatten();
    diagnostic.boundary("steady", || {
        let _ = phase_tx.send((PHASE_STEADY, tokio::time::Instant::now()));
    })?;
    // Phase markers are line-buffered onto stdout so the harness snapshots
    // server-side counters at exactly the boundaries this process uses.
    println!("mmo-client: phase steady");
    tokio::time::sleep(options.steady).await;
    let quic_after_steady = sample_quic(&shared.registry);
    let cpu_after_steady = self_cpu_ms();
    let rss_after_steady = self_rss_mb();
    host_udp_samples.drain = options.diagnostic_host_udp.then(sample_host_udp).flatten();
    diagnostic.boundary("drain", || {
        let _ = phase_tx.send((PHASE_DRAIN, tokio::time::Instant::now()));
    })?;
    println!("mmo-client: phase drain");
    tokio::time::sleep(options.drain).await;
    Ok(SteadyReadings {
        quic_after_connect,
        quic_before_steady,
        cpu_before_steady,
        rss_before_steady,
        phase_barrier,
        shards_at_steady,
        quic_after_steady,
        cpu_after_steady,
        rss_after_steady,
    })
}

pub(super) async fn storm_phase(
    options: &Options,
    setup: &RunSetup,
    diagnostic: &mut receiver_diagnostic::Diagnostic,
) -> Result<(bool, AnchoredStorm), Box<dyn std::error::Error>> {
    let shared = &setup.shared;
    let phase_tx = &setup.phase_tx;
    let storm_ran = options.storm_cohort > 0;
    let mut anchored = AnchoredStorm::default();
    if storm_ran && options.storm_anchored {
        // Every realm process severs together: a second rendezvous of the
        // same barrier parties, then the sever flip on this process's clock.
        anchored.sever_barrier = match &options.phase_barrier {
            Some(barrier) => Some(wait_for_phase_barrier(barrier, Some("sever")).await?),
            None => None,
        };
        let sever_at = tokio::time::Instant::now();
        let sever_ns = monotonic_ns();
        anchored.sever_unix_ms = Some(unix_now_ms()?);
        anchored.sever_monotonic_ns = Some(sever_ns);
        shared.storm_reconnect_anchor_ns.store(
            sever_ns.saturating_add(options.storm_reconnect_delay.as_nanos() as u64),
            Ordering::Relaxed,
        );
        let _ = phase_tx.send((PHASE_SEVER, sever_at));
        println!("mmo-client: phase sever cohort={}", options.storm_cohort);
        tokio::time::sleep_until(sever_at + options.storm_reconnect_delay).await;
        anchored.storm_start_unix_ms = Some(unix_now_ms()?);
        anchored.storm_start_monotonic_ns = Some(monotonic_ns());
        diagnostic.boundary("storm", || {
            let _ = phase_tx.send((PHASE_STORM, tokio::time::Instant::now()));
        })?;
        println!("mmo-client: phase storm cohort={}", options.storm_cohort);
        tokio::time::sleep(options.storm_window).await;
        anchored.shards_at_storm_end = shared.shard_live_snapshot();
        anchored.storm_end_unix_ms = Some(unix_now_ms()?);
        anchored.storm_end_monotonic_ns = Some(monotonic_ns());
        diagnostic.boundary("post-storm", || {
            let _ = phase_tx.send((PHASE_POST, tokio::time::Instant::now()));
        })?;
        println!("mmo-client: phase post-storm");
        tokio::time::sleep(options.post_storm).await;
    } else if storm_ran {
        diagnostic.boundary("storm", || {
            let _ = phase_tx.send((PHASE_STORM, tokio::time::Instant::now()));
        })?;
        println!("mmo-client: phase storm cohort={}", options.storm_cohort);
        tokio::time::sleep(options.storm_window).await;
        diagnostic.boundary("post-storm", || {
            let _ = phase_tx.send((PHASE_POST, tokio::time::Instant::now()));
        })?;
        println!("mmo-client: phase post-storm");
        tokio::time::sleep(options.post_storm).await;
    }
    Ok((storm_ran, anchored))
}

pub(super) async fn idle_phase(
    options: &Options,
    setup: &mut RunSetup,
    diagnostic: &mut receiver_diagnostic::Diagnostic,
) -> Result<IdleReadings, Box<dyn std::error::Error>> {
    let shared = &setup.shared;
    let phase_tx = &setup.phase_tx;
    let host_udp_samples = &mut setup.host_udp_samples;
    host_udp_samples.idle = options.diagnostic_host_udp.then(sample_host_udp).flatten();
    let shards_at_idle = shared.shard_live_snapshot();
    diagnostic.boundary("idle", || {
        let _ = phase_tx.send((PHASE_IDLE, tokio::time::Instant::now()));
    })?;
    println!("mmo-client: phase idle");
    tokio::time::sleep(PHASE_SETTLE).await;
    let quic_after_drive = sample_quic(&shared.registry);
    let cpu_after_drive = self_cpu_ms();
    let rss_drive = self_rss_mb();
    tokio::time::sleep(options.idle.saturating_sub(PHASE_SETTLE)).await;
    let cpu_after_idle = self_cpu_ms();
    let rss_idle = self_rss_mb();
    Ok(IdleReadings {
        shards_at_idle,
        quic_after_drive,
        cpu_after_drive,
        rss_drive,
        cpu_after_idle,
        rss_idle,
    })
}

pub(super) async fn stop_phase(
    setup: &RunSetup,
    handles: &mut [JoinHandle<()>],
    diagnostic: &mut receiver_diagnostic::Diagnostic,
) -> Result<(), Box<dyn std::error::Error>> {
    let phase_tx = &setup.phase_tx;
    diagnostic.boundary("stop", || {
        let _ = phase_tx.send((PHASE_STOP, tokio::time::Instant::now()));
    })?;
    println!("mmo-client: phase stop");
    let join_deadline = Instant::now() + JOIN_TIMEOUT;
    while Instant::now() < join_deadline && handles.iter().any(|h| !h.is_finished()) {
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    for h in handles.iter() {
        if !h.is_finished() {
            h.abort();
        }
    }
    // An aborted task ends at its next poll, so this bound only trips if
    // a session blocks its worker without yielding.
    tokio::time::timeout(ABORTED_JOIN_TIMEOUT, join_sessions(handles))
        .await
        .map_err(|_| "mmo-client: aborted session tasks did not finish")?
}

/// Join every session task, aborted ones included, so none outlives the run,
/// and fail the run if any panicked: its counters would be missing from the
/// report without a trace.
pub(super) async fn join_sessions(
    handles: &mut [JoinHandle<()>],
) -> Result<(), Box<dyn std::error::Error>> {
    let mut panicked = 0usize;
    for h in handles {
        if let Err(e) = h.await {
            panicked += usize::from(e.is_panic());
        }
    }
    if panicked > 0 {
        return Err(format!("mmo-client: {panicked} session task(s) panicked").into());
    }
    Ok(())
}
