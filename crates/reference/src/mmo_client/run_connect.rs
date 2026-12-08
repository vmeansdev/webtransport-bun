use super::*;
use crate::g6_sharding::{placement_slot, OpeningRecord, OPENING};
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::{watch, Semaphore};
use tokio::task::JoinHandle;

struct SessionLaunch {
    index: usize,
    endpoint: Arc<ClientEndpoint>,
    shared: Arc<Shared>,
    permits: Arc<Semaphore>,
    storm_permits: Arc<Semaphore>,
    phase: watch::Receiver<(u8, tokio::time::Instant)>,
    options: Options,
    phase_offset: f64,
    connect_started: Instant,
}

pub(super) struct ConnectPhase {
    pub(super) handles: Vec<JoinHandle<()>>,
    pub(super) cpu0: Option<f64>,
    pub(super) cpu_after_connect: Option<f64>,
    pub(super) connect_wall: Duration,
    pub(super) connect_timed_out: bool,
}

async fn connect_and_hold(launch: SessionLaunch) {
    let SessionLaunch {
        index: i,
        endpoint,
        shared,
        permits,
        storm_permits,
        mut phase,
        options,
        phase_offset,
        connect_started,
    } = launch;
    let permit = match permits.acquire_owned().await {
        Ok(p) => p,
        Err(_) => return,
    };
    if let Ok(mut offsets) = shared.connect_start_offsets_ns.lock() {
        offsets.push(
            connect_started
                .elapsed()
                .as_nanos()
                .min(u128::from(u64::MAX)) as u64,
        );
    }
    let started = Instant::now();
    let opening = Arc::new(OpeningRecord::default());
    let connected = OPENING
        .scope(Arc::clone(&opening), endpoint.connect(&options.url))
        .await;
    let elapsed_ms = started.elapsed().as_millis() as u64;
    drop(permit);
    // The shard this connection was placed on, from the DCID quinn
    // actually used (sharded arms only).
    let opening_slot = opening.take().and_then(|o| {
        options
            .shard_count
            .and_then(|count| placement_slot(&o.dcid, count))
    });
    let conn = match connected {
        Ok(conn) => {
            shared.sessions.ok.fetch_add(1, Ordering::Relaxed);
            shared.shard_live(opening_slot, 1);
            if let Ok(mut l) = shared.latencies.lock() {
                l.push(elapsed_ms);
            }
            conn
        }
        Err(e) => {
            shared.sessions.err.fetch_add(1, Ordering::Relaxed);
            // The endpoint's local address is the source ip:port the
            // server logs as the peer, so one failed session can be
            // paired across the two hosts; elapsed narrows it in time.
            let endpoint_addr = endpoint
                .local_addr()
                .map(|addr| addr.to_string())
                .unwrap_or_else(|_| "?".to_string());
            shared.record_error(format!(
                "{e} [endpoint={endpoint_addr} elapsed_ms={elapsed_ms}]"
            ));
            shared.sessions.connect_done.fetch_add(1, Ordering::Relaxed);
            return;
        }
    };
    if let Ok(mut live) = shared.registry.lock() {
        live.push(conn.quic_connection().clone());
    }
    shared.sessions.connect_done.fetch_add(1, Ordering::Relaxed);
    hold_session(
        i,
        conn,
        endpoint,
        storm_permits,
        &mut phase,
        &options,
        phase_offset,
        shared.as_ref(),
        opening_slot,
    )
    .await;
}

pub(super) async fn connect_phase(
    options: &Options,
    setup: &RunSetup,
    diagnostic: &mut receiver_diagnostic::Diagnostic,
) -> Result<ConnectPhase, Box<dyn std::error::Error>> {
    let active_workload_sessions = setup.active_workload_sessions;
    let endpoints = &setup.endpoints;
    let shared = &setup.shared;
    let permits = &setup.permits;
    let storm_permits = &setup.storm_permits;
    let phase_rx = &setup.phase_rx;
    let cpu0 = self_cpu_ms();
    let connect_started = diagnostic.boundary("connect", Instant::now)?;
    let connect_deadline = connect_started + options.connect_timeout;
    let mut handles = Vec::with_capacity(options.sessions);
    for i in 0..options.sessions {
        let start_offset = connect_start_offset(i, options.connect_rate_per_sec);
        if connect_started + start_offset >= connect_deadline {
            break;
        }
        if !start_offset.is_zero() {
            tokio::time::sleep_until(tokio::time::Instant::from_std(
                connect_started + start_offset,
            ))
            .await;
        }
        let endpoint = Arc::clone(&endpoints[endpoint_index(i, endpoints.len())]);
        let shared = Arc::clone(shared);
        let permits = Arc::clone(permits);
        let storm_permits = Arc::clone(storm_permits);
        let phase = phase_rx.clone();
        let options = options.clone();
        let phase_offset =
            if options.stagger_sends && session_drives_workload(i, active_workload_sessions) {
                i as f64 / active_workload_sessions as f64
            } else {
                0.0
            };
        handles.push(tokio::spawn(connect_and_hold(SessionLaunch {
            index: i,
            endpoint,
            shared,
            permits,
            storm_permits,
            phase,
            options,
            phase_offset,
            connect_started,
        })));
    }

    let mut connect_timed_out = false;
    loop {
        if shared.sessions.connect_done.load(Ordering::Relaxed) as usize >= options.sessions {
            break;
        }
        if Instant::now() >= connect_deadline {
            connect_timed_out = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    if active_workload_sessions < options.sessions {
        tokio::time::sleep(PASSIVE_CLASSIFICATION_SETTLE).await;
    }
    let connect_wall = connect_started.elapsed();
    let cpu_after_connect = self_cpu_ms();
    println!(
        "mmo-client: connect phase done ok={} err={} wall={:.1}s timed_out={}",
        shared.sessions.ok.load(Ordering::Relaxed),
        shared.sessions.err.load(Ordering::Relaxed),
        connect_wall.as_secs_f64(),
        connect_timed_out
    );
    Ok(ConnectPhase {
        handles,
        cpu0,
        cpu_after_connect,
        connect_wall,
        connect_timed_out,
    })
}
