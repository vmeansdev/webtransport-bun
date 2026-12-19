use super::*;
use crate::g6_protocol::G6ServerCorePlan;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::task::JoinSet;
use wtransport::endpoint::IncomingSession;
use wtransport::{Endpoint, Identity, ServerConfig};

pub(super) async fn run(options: Options) -> Result<(), Box<dyn std::error::Error>> {
    if let Some(path) = options.ready_path.as_deref() {
        clear_ready_marker(path)?;
    }
    let plan = G6ServerCorePlan::registered();
    let identity = Identity::load_pemfiles(&options.cert_pem, &options.key_pem).await?;
    let transport = apply_transport_settings(options.server_settings)?;
    let config = ServerConfig::builder()
        .with_bind_default(options.port)
        .with_custom_transport(identity, transport)
        .max_idle_timeout(Some(Duration::from_millis(
            options.server_settings.limits.idle_timeout_ms,
        )))?
        .build();
    let endpoint = Endpoint::server(config)?;
    let shared = Arc::new(SharedState::new(options.server_settings));
    let stop = Arc::new(AtomicBool::new(false));
    let emitter = tokio::spawn(emitter_loop(
        Arc::clone(&shared),
        options.phase_path.clone(),
        options.clone(),
        Arc::clone(&stop),
    ));
    let accept_shared = Arc::clone(&shared);
    let accept_stop_task = Arc::clone(&stop);
    let acceptor = tokio::spawn(async move {
        let mut sessions = SessionTasks::new();
        while !accept_stop_task.load(Ordering::Relaxed) {
            let incoming =
                match tokio::time::timeout(Duration::from_millis(250), endpoint.accept()).await {
                    Ok(incoming) => incoming,
                    Err(_) => continue,
                };
            sessions.spawn(serve_connection(incoming, Arc::clone(&accept_shared)));
        }
        sessions
    });
    if let Some(path) = options.ready_path.as_deref() {
        publish_ready_marker(path, options.port)?;
    }

    let total_wait = Duration::from_secs(options.duration_secs + options.idle_secs)
        + Duration::from_millis(options.drain_ms);
    tokio::time::sleep(total_wait).await;
    stop.store(true, Ordering::Relaxed);
    if let Some(path) = options.phase_path.clone() {
        let _ = std::fs::write(path, "stop\n");
    }
    let emitted = emitter.await;
    let connections = shared
        .connections
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clone();
    for handle in &connections {
        handle.connection.close(0u32.into(), b"g6-server-stop");
    }
    // Instrument revision: the per-connection tasks are joined within the
    // existing 100 ms close grace, which stays a floor, and anything still
    // running then is aborted, so shutdown stays bounded. The measured window
    // has ended by now; see docs/TEST_CONTRACTS.md.
    let close_deadline = tokio::time::Instant::now() + Duration::from_millis(100);
    // The acceptor sees the flag within one 250 ms accept timeout. Joining
    // both tasks reports a panic instead of a summary built without them.
    let accepted = acceptor.await;
    emitted.map_err(|e| format!("g6-server: emitter task failed: {e}"))?;
    let sessions = accepted.map_err(|e| format!("g6-server: acceptor task failed: {e}"))?;
    let session_tasks = sessions.join_until(close_deadline).await;
    tokio::time::sleep_until(close_deadline).await;

    let counters = shared
        .counters
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clone();
    let measurements = shared
        .measurements
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clone();
    let raw_stats = aggregate_connection_stats(&connections);
    let phase = phase_from_file(options.phase_path.as_ref());
    let summary = build_summary_json(
        &options,
        &plan,
        &counters,
        raw_stats,
        &measurements,
        &phase,
        session_tasks,
    );
    if let Some(path) = &options.summary_json {
        std::fs::write(path, format!("{summary}\n"))?;
    }
    println!("g6-server: summary {summary}");
    Ok(())
}

async fn serve_connection(incoming: IncomingSession, shared: Arc<SharedState>) {
    let remote_address = incoming.remote_address();
    if !admit_handshake(&shared, monotonic_ms(), remote_address) {
        return;
    }
    let Ok(session_request) = incoming.await else {
        release_handshake(&shared);
        return;
    };
    if !admit_session_slot(&shared) {
        release_handshake(&shared);
        return;
    }
    let Ok(connection) = session_request.accept().await else {
        release_handshake(&shared);
        release_session_slot(&shared);
        return;
    };
    release_handshake(&shared);
    let handle = SessionHandle {
        connection: connection.clone(),
        kind: Arc::new(Mutex::new(SessionKind::Player)),
        alive: Arc::new(AtomicBool::new(true)),
    };
    shared
        .connections
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .push(handle.clone());
    // Both rejectors end when the connection closes, as the receive loop does.
    let mut helpers = JoinSet::new();
    helpers.spawn(reject_incoming_bidi_streams(
        connection.clone(),
        Arc::clone(&shared),
    ));
    helpers.spawn(reject_incoming_uni_streams(connection, Arc::clone(&shared)));
    receive_loop(handle, shared).await;
    join_helpers(helpers).await;
}
