//! What a session's handle says while its session lives, and after.

use super::*;
use crate::client::insecure_loopback_client_config;
use crate::close_info::SessionEvent;
use crate::server_metrics::ServerMetrics;
use crate::server_spawn::{ServerSpawn, ShutdownOnDrop, spawn_server_instance};
use crate::server_tls::build_default_dev_resolver;
use crate::session_registry::Arrival;
use std::sync::Arc;
use std::time::Duration;

#[test]
fn session_handle_exposes_constructor_identity() {
    let handle = SessionHandle::new("sess-1".into(), "127.0.0.1".into(), 4433);
    assert_eq!(handle.id(), "sess-1");
    assert_eq!(handle.peer_ip(), "127.0.0.1");
    assert_eq!(handle.peer_port(), 4433);
    // No registry entry: no 0-RTT, so the handshake was confirmed.
    assert!(!handle.has_0rtt());
    assert!(handle.handshake_confirmed());
}

#[test]
fn connection_stats_and_close_are_safe_for_unknown_session() {
    let handle = SessionHandle::new("missing-session".into(), "10.0.0.1".into(), 9);
    assert!(handle.connection_stats().unwrap().is_none());
    assert!(handle.close(Some(3990), Some("gone".into())).is_ok());
}

#[test]
fn metrics_snapshot_returns_zeros_for_unknown_session() {
    let handle = SessionHandle::new("missing-metrics".into(), "::1".into(), 1);
    let snap = handle.metrics_snapshot().unwrap();
    assert_eq!(snap.datagrams_in, 0.0);
    assert_eq!(snap.datagrams_out, 0.0);
    assert_eq!(snap.streams_active, 0);
    assert_eq!(snap.queued_bytes, 0.0);
}

/// A handle keeps its session's 0-RTT state past the registry entry, so a
/// session read for the first time after it ended still says whether it was
/// accepted in 0-RTT and whether its handshake confirmed.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_handle_reads_its_live_session_and_outlives_it() {
    let server_id = crate::engine::next_server_id();
    let metrics = Arc::<ServerMetrics>::default();
    let (session_tx, mut accepted) = tokio::sync::mpsc::channel(4);
    let (shutdown_tx, port) = spawn_server_instance(ServerSpawn {
        engine: Arc::clone(crate::host::engine()),
        session_tx: Some(session_tx),
        ..ServerSpawn::local(
            server_id,
            Arc::clone(&metrics),
            build_default_dev_resolver().expect("resolver"),
        )
    })
    .expect("server start");
    let _shutdown = ShutdownOnDrop(Some(shutdown_tx));
    let endpoint =
        wtransport::Endpoint::client(insecure_loopback_client_config().expect("client config"))
            .expect("client endpoint");
    let conn = endpoint
        .connect(format!("https://127.0.0.1:{port}/"))
        .await
        .expect("connect");
    let event = tokio::time::timeout(Duration::from_secs(5), accepted.recv())
        .await
        .expect("accept timeout");
    let Some(SessionEvent::Accepted(accepted)) = event else {
        panic!("expected Accepted, got {event:?}");
    };

    let handle = SessionHandle::new(accepted.id, accepted.peer_ip, accepted.peer_port);
    assert!(handle.connection_stats().unwrap().is_some());
    assert_eq!(handle.metrics_snapshot().unwrap().streams_active, 0);
    assert!(!handle.has_0rtt());
    assert!(handle.handshake_confirmed());

    handle.close(Some(7), Some("done".into())).unwrap();
    let closed = tokio::time::timeout(Duration::from_secs(5), conn.closed()).await;
    closed.expect("the close reaches the peer");

    let early_id = "handle-0rtt".to_string();
    let _early = sessions().insert(
        early_id.clone(),
        server_id,
        conn,
        metrics,
        crate::limits::Limits::default(),
        Arrival::EarlyData,
    );
    let early = SessionHandle::new(early_id.clone(), "127.0.0.1".into(), 1);
    assert!(early.has_0rtt());
    assert!(!early.handshake_confirmed());
    sessions()
        .zero_rtt_state(&early_id)
        .expect("entry")
        .confirm();
    sessions().remove(&early_id);
    assert!(sessions().zero_rtt_state(&early_id).is_none());
    assert!(early.has_0rtt());
    assert!(early.handshake_confirmed());
}
