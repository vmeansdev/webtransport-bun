use super::ServerHandle;
use crate::panic_guard::poison;
use crate::server::{
    ServerRuntimeState, remove_sni_cert_state, replace_sni_certs_state, rotate_default_cert,
    rotate_tls_config, set_unknown_sni_policy_state, upsert_sni_cert_state,
};
use crate::server_metrics::ServerMetrics;
use crate::server_tls::build_default_dev_resolver;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use tokio::sync::watch;

/// Closes as `close()` does, minus the promise.
async fn close(handle: &ServerHandle) {
    let drain = handle.begin_closing().expect("close");
    let err = drain.await;
    assert!(err.is_none(), "close: {err:?}");
}

fn self_signed_pem() -> (String, String) {
    let identity = wtransport::Identity::self_signed(["localhost"]).expect("identity");
    let cert_pem = identity
        .certificate_chain()
        .as_slice()
        .iter()
        .map(wtransport::tls::Certificate::to_pem)
        .collect::<Vec<_>>()
        .join("");
    let key_pem = identity.private_key().to_secret_pem();
    (cert_pem, key_pem)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn server_handle_for_test_covers_tls_close_and_snapshots() {
    let (cert_pem, key_pem) = self_signed_pem();
    let server_id = u64::MAX - 31;
    let metrics = Arc::new(ServerMetrics::default());
    let (shutdown_tx, _shutdown_rx) = watch::channel(());
    let handle = ServerHandle::for_test(
        server_id,
        9,
        Arc::clone(&metrics),
        ServerRuntimeState {
            shutdown_tx: Some(shutdown_tx),
            tls_resolver: build_default_dev_resolver().expect("resolver"),
            explicit_default_cert: true,
        },
    );
    assert_eq!(handle.port(), 9);
    handle
        .rotation({
            let (cert_pem, key_pem) = (cert_pem.clone(), key_pem.clone());
            move |s| rotate_default_cert(s, &cert_pem, &key_pem)
        })
        .await
        .expect("update_cert");
    let tls_json = format!(
        r#"{{"certPem":{},"keyPem":{},"sni":[],"unknownSniPolicy":"reject"}}"#,
        serde_json::to_string(&cert_pem).unwrap(),
        serde_json::to_string(&key_pem).unwrap()
    );
    handle
        .rotation(move |s| rotate_tls_config(s, &tls_json))
        .await
        .expect("update_tls");
    let sni_json = format!(
        r#"[{{"serverName":"x.example","certPem":{},"keyPem":{}}}]"#,
        serde_json::to_string(&cert_pem).unwrap(),
        serde_json::to_string(&key_pem).unwrap()
    );
    handle
        .rotation(move |s| replace_sni_certs_state(s, &sni_json))
        .await
        .expect("replace_sni");
    handle
        .rotation({
            let (cert_pem, key_pem) = (cert_pem.clone(), key_pem.clone());
            move |s| upsert_sni_cert_state(s, "y.example", &cert_pem, &key_pem)
        })
        .await
        .expect("upsert");
    handle
        .rotation(|s| set_unknown_sni_policy_state(s, "default"))
        .await
        .expect("policy");
    let snap = handle.tls_snapshot().expect("tls snap");
    assert_eq!(snap.sni_server_names, ["x.example", "y.example"]);
    assert_eq!(snap.unknown_sni_policy, "default");
    // Compare the getter with the configured knob, independently of the
    // implementation's cached resolver. Invalid values use the default path.
    let requested = std::env::var("WEBTRANSPORT_NATIVE_SERVER_UDP_SNDBUF_BYTES")
        .ok()
        .filter(|s| s.bytes().all(|b| b.is_ascii_digit()))
        .and_then(|s| s.parse::<u32>().ok())
        .filter(|v| (65_536..=67_108_864).contains(v))
        .unwrap_or(0);
    assert_eq!(handle.server_udp_send_buffer_bytes(), requested);
    handle
        .rotation(|s| remove_sni_cert_state(s, "x.example"))
        .await
        .expect("remove");
    let after_remove = handle.tls_snapshot().expect("snapshot after removal");
    assert_eq!(after_remove.sni_server_names, ["y.example"]);
    assert_eq!(after_remove.unknown_sni_policy, "default");
    let _ = handle.metrics_snapshot().expect("metrics");
    close(&handle).await;
    let after_close = handle
        .rotation(|s| remove_sni_cert_state(s, "y.example"))
        .await
        .expect_err("a closed server refuses rotation");
    assert!(
        after_close.to_string().starts_with("E_SESSION_CLOSED"),
        "a closed server refuses rotation: {}",
        after_close
    );
}

/// A rotation's task owns the server's core: one still pending when its
/// handle is finalized (a worker torn down mid-rotation) runs against the
/// server intact, where an `async fn(&self)` read the freed handle.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_rotation_outlives_its_handle() {
    let (cert_pem, key_pem) = self_signed_pem();
    let (shutdown_tx, _shutdown_rx) = watch::channel(());
    let handle = ServerHandle::for_test(
        u64::MAX - 33,
        9,
        Arc::default(),
        ServerRuntimeState {
            shutdown_tx: Some(shutdown_tx),
            tls_resolver: build_default_dev_resolver().expect("resolver"),
            explicit_default_cert: true,
        },
    );
    let core = Arc::downgrade(&handle.core);
    let rotation =
        handle.rotation(move |s| upsert_sni_cert_state(s, "z.example", &cert_pem, &key_pem));
    drop(handle);
    assert!(
        core.upgrade().is_some(),
        "the pending rotation holds the core"
    );
    rotation
        .await
        .expect("the rotation runs after its handle is gone");
    assert!(core.upgrade().is_none(), "and lets the core go when done");
    let refused = ServerHandle::for_test(
        u64::MAX - 34,
        9,
        Arc::default(),
        ServerRuntimeState {
            shutdown_tx: Some(watch::channel(()).0),
            tls_resolver: build_default_dev_resolver().expect("resolver"),
            explicit_default_cert: true,
        },
    )
    .rotation(|s| remove_sni_cert_state(s, "absent.example"))
    .await;
    assert!(refused.is_err(), "a failing rotation still rejects");
}

/// A panic under one of the server's locks must not leave a server that can
/// never be closed.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn close_still_stops_a_server_whose_locks_are_poisoned() {
    let (shutdown_tx, mut shutdown_rx) = watch::channel(());
    let (session_tx, mut sessions) = tokio::sync::mpsc::channel(1);
    let (log_tx, mut logs) = tokio::sync::mpsc::channel(1);
    let handle = ServerHandle::for_test(
        u64::MAX - 32,
        9,
        Arc::default(),
        ServerRuntimeState {
            shutdown_tx: Some(shutdown_tx),
            tls_resolver: build_default_dev_resolver().expect("resolver"),
            explicit_default_cert: true,
        },
    );
    *handle.core.session_tx.lock().unwrap() = Some(session_tx);
    *handle.core.log_tx.lock().unwrap() = Some(log_tx);
    poison(&handle.core.state);
    poison(&handle.core.session_tx);
    poison(&handle.core.log_tx);
    close(&handle).await;
    assert!(shutdown_rx.changed().await.is_ok(), "the accept loop stops");
    assert!(sessions.recv().await.is_none(), "session events end");
    assert!(logs.recv().await.is_none(), "log events end");
}

#[test]
fn server_opts_congestion_control_maps_to_expected_controllers() {
    use crate::client::{
        CongestionControlMode, congestion_controller_label, parse_congestion_control,
    };
    use serde_json::json;

    let cases = [
        (json!({}), CongestionControlMode::Default, "cubic"),
        (
            json!({ "congestionControl": "default" }),
            CongestionControlMode::Default,
            "cubic",
        ),
        (
            json!({ "congestionControl": "throughput" }),
            CongestionControlMode::Throughput,
            "bbr",
        ),
        (
            json!({ "congestionControl": "low-latency" }),
            CongestionControlMode::LowLatency,
            "new_reno",
        ),
    ];
    for (opts, expected_mode, expected_label) in cases {
        let mode = parse_congestion_control(&opts).expect("server opts should parse");
        assert_eq!(mode, expected_mode);
        assert_eq!(congestion_controller_label(mode), expected_label);
    }
}

#[test]
fn server_opts_congestion_control_rejects_unknown_value() {
    use crate::client::parse_congestion_control;
    use serde_json::json;

    let err = parse_congestion_control(&json!({ "congestionControl": "warp-speed" }))
        .expect_err("unknown mode must be rejected");
    assert_eq!(
        err.to_string(),
        "E_INVALID_ARGUMENT: congestionControl must be \"default\", \"throughput\", or \"low-latency\", got \"warp-speed\"",
        "an unknown congestionControl is a malformed argument"
    );
}

#[test]
fn a_diagnostics_control_refusal_carries_one_internal_code() {
    let err = super::send_path_diagnostics_control(Some("no such phase"))
        .expect_err("an unknown phase is refused");
    assert_eq!(
        err.to_string(),
        "E_INTERNAL: codeless: unknown native diagnostic phase",
        "the refusal must carry exactly one code"
    );
}

/// Counts what the environment's teardown takes back from a server.
#[derive(Default)]
struct Callback(AtomicUsize);

impl crate::tsfn_slot::Abandon for Callback {
    fn abandon(&self) {
        self.0.fetch_add(1, Ordering::SeqCst);
    }
}

/// A server under test with live channels, noted under `env_key` as a create
/// in that environment would note it.
struct NotedServer {
    handle: ServerHandle,
    shutdown_rx: watch::Receiver<()>,
    sessions: tokio::sync::mpsc::Receiver<crate::SessionEvent>,
    logs: tokio::sync::mpsc::Receiver<crate::LogEvent>,
    callback: Arc<Callback>,
}

fn noted_server(server_id: u64, env_key: usize, metrics: Arc<ServerMetrics>) -> NotedServer {
    let (shutdown_tx, shutdown_rx) = watch::channel(());
    let (session_tx, sessions) = tokio::sync::mpsc::channel(1);
    let (log_tx, logs) = tokio::sync::mpsc::channel(1);
    let callback = Arc::new(Callback::default());
    let handle = ServerHandle {
        port: 9,
        core: Arc::new(super::ServerCore {
            server_id,
            metrics,
            session_tx: std::sync::Mutex::new(Some(session_tx)),
            log_tx: std::sync::Mutex::new(Some(log_tx)),
            state: std::sync::Mutex::new(ServerRuntimeState {
                shutdown_tx: Some(shutdown_tx),
                tls_resolver: build_default_dev_resolver().expect("resolver"),
                explicit_default_cert: true,
            }),
            runtime: tokio::runtime::Handle::current(),
            callbacks: vec![Arc::clone(&callback) as Arc<dyn crate::tsfn_slot::Abandon>],
            closing: Default::default(),
        }),
    };
    super::teardown::note_open(&handle.core, env_key);
    NotedServer {
        handle,
        shutdown_rx,
        sessions,
        logs,
        callback,
    }
}

/// A worker torn down without closing its server: the environment's cleanup
/// hook closes it as close() would, stopping the accept loop, ending session
/// events and draining, and forgets it. A socket still held makes the drain
/// note it on the log channel, which closes only after the drain.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_environment_teardown_closes_the_servers_it_never_closed() {
    let env_key = 0x5e4e_0001;
    let metrics = Arc::new(ServerMetrics::default());
    let held_socket = Arc::new(());
    metrics.udp_socket.record_token(&held_socket);
    let mut server = noted_server(u64::MAX - 33, env_key, metrics);
    let other_env = noted_server(u64::MAX - 34, 0x5e4e_0003, Arc::default());
    assert!(super::teardown::is_noted(u64::MAX - 33));

    super::teardown::release_env(env_key);

    let bound = std::time::Duration::from_secs(5);
    let stopped = tokio::time::timeout(bound, server.shutdown_rx.changed()).await;
    assert!(matches!(stopped, Ok(Ok(()))), "the accept loop stops");
    let sessions = tokio::time::timeout(bound, server.sessions.recv()).await;
    assert!(matches!(sessions, Ok(None)), "session events end");
    let note = tokio::time::timeout(bound, server.logs.recv()).await;
    assert!(
        matches!(&note, Ok(Some(event)) if event.msg == crate::server::SOCKET_HELD_LOG),
        "the drain ran and noted the held socket"
    );
    let logs = tokio::time::timeout(bound, server.logs.recv()).await;
    assert!(matches!(logs, Ok(None)), "log events end after the drain");
    assert!(
        !super::teardown::is_noted(u64::MAX - 33),
        "forgotten once closed"
    );
    assert_eq!(
        server.callback.0.load(Ordering::SeqCst),
        1,
        "its event callbacks are taken back on the teardown's thread"
    );
    assert_eq!(
        other_env.callback.0.load(Ordering::SeqCst),
        0,
        "another environment keeps its callbacks"
    );
    assert!(
        super::teardown::is_noted(u64::MAX - 34),
        "another environment's server is left alone"
    );
    assert!(
        other_env
            .handle
            .core
            .state
            .lock()
            .unwrap()
            .shutdown_tx
            .is_some()
    );
}

/// A server closed normally, or finalized, is forgotten, so its environment's
/// teardown never closes it a second time.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_closed_or_finalized_server_is_not_closed_again_at_teardown() {
    let env_key = 0x5e4e_0002;
    let closed = noted_server(u64::MAX - 35, env_key, Arc::default());
    let finalized = noted_server(u64::MAX - 36, env_key, Arc::default());
    close(&closed.handle).await;
    assert!(
        !super::teardown::is_noted(u64::MAX - 35),
        "close forgets it once drained"
    );
    drop(finalized.handle);
    assert!(
        !super::teardown::is_noted(u64::MAX - 36),
        "finalizing forgets it"
    );

    // Re-armed after its close: a second close would take this sender.
    let (session_tx, _sessions) = tokio::sync::mpsc::channel(1);
    *closed.handle.core.session_tx.lock().unwrap() = Some(session_tx);
    super::teardown::release_env(env_key);
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    assert!(
        closed.handle.core.session_tx.lock().unwrap().is_some(),
        "the teardown closed a closed server again"
    );
}

/// close() takes its first step before it returns, on the JS thread: the
/// server is marked closing, stops accepting and ends session events before
/// the drain is first polled, so a worker torn down straight after close()
/// never closes it again. It stays noted until the drain ends, then is
/// forgotten. The drain owns the server: the handle finalized under it (Bun
/// does at a worker's teardown) leaves what it reads intact.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn close_takes_its_first_step_before_it_returns_and_outlives_its_handle() {
    let env_key = 0x5e4e_0004;
    let metrics = Arc::new(ServerMetrics::default());
    let held_socket = Arc::new(());
    metrics.udp_socket.record_token(&held_socket);
    let mut server = noted_server(u64::MAX - 37, env_key, metrics);
    let drain = server.handle.begin_closing().expect("close begins");
    assert!(
        server.handle.core.closing.load(Ordering::SeqCst),
        "marked closing when close() returns"
    );
    assert!(
        super::teardown::is_noted(u64::MAX - 37),
        "noted while its close drains"
    );
    assert!(
        server.shutdown_rx.has_changed().unwrap_or(true),
        "the accept loop is told to stop when close() returns"
    );
    assert!(
        matches!(
            server.sessions.try_recv(),
            Err(tokio::sync::mpsc::error::TryRecvError::Disconnected)
        ),
        "session events end when close() returns"
    );
    drop(server.handle);
    drop(held_socket);
    let bound = std::time::Duration::from_secs(5);
    let err = tokio::time::timeout(bound, drain).await;
    assert!(matches!(err, Ok(None)), "the drain ends cleanly: {err:?}");
    let logs = tokio::time::timeout(bound, server.logs.recv()).await;
    assert!(matches!(logs, Ok(None)), "log events end with the drain");
    super::teardown::release_env(env_key);
    assert_eq!(
        server.callback.0.load(Ordering::SeqCst),
        0,
        "a finalized server leaves its teardown nothing to take back"
    );
}

/// A worker torn down while its server's close drains: the teardown takes the
/// closing server's event callbacks back on its own thread, so no runtime
/// thread releases them after the host tore them down, but never closes the
/// server a second time.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_teardown_takes_back_a_closing_servers_callbacks_without_closing_it_again() {
    let env_key = 0x5e4e_0005;
    let metrics = Arc::new(ServerMetrics::default());
    let held_socket = Arc::new(());
    metrics.udp_socket.record_token(&held_socket);
    let server = noted_server(u64::MAX - 38, env_key, metrics);
    let drain = server.handle.begin_closing().expect("close begins");
    // Re-armed after close's first step: a second close would take it.
    let (session_tx, _sessions) = tokio::sync::mpsc::channel(1);
    *server.handle.core.session_tx.lock().unwrap() = Some(session_tx);

    super::teardown::release_env(env_key);

    assert_eq!(
        server.callback.0.load(Ordering::SeqCst),
        1,
        "a closing server's callbacks are taken back at teardown"
    );
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    assert!(
        server.handle.core.session_tx.lock().unwrap().is_some(),
        "the teardown closed a closing server again"
    );
    drop(held_socket);
    let err = tokio::time::timeout(std::time::Duration::from_secs(5), drain).await;
    assert!(matches!(err, Ok(None)), "its own close drains: {err:?}");
}

#[tokio::test]
async fn failed_close_start_rejects_the_returned_promise() {
    let (tx, rx) = tokio::sync::oneshot::channel();
    let begun: crate::error::WtResult<std::future::Ready<Option<String>>> =
        Err(crate::error::WtError::exact("E_INTERNAL: begin failed"));
    let promise = super::ops::finish_close(
        &tokio::runtime::Handle::current(),
        begun,
        Ok((42, move |result: crate::error::WtResult<()>| {
            tx.send(result).unwrap()
        })),
    )
    .unwrap();
    assert_eq!(promise, 42);
    assert_eq!(
        tokio::time::timeout(std::time::Duration::from_secs(2), rx)
            .await
            .unwrap()
            .unwrap()
            .unwrap_err()
            .to_string(),
        "E_INTERNAL: begin failed"
    );
}

#[tokio::test]
async fn failed_close_promise_still_runs_the_drain() {
    let (tx, rx) = tokio::sync::oneshot::channel();
    type Settle = fn(crate::error::WtResult<()>);
    let made: napi::Result<((), Settle)> = Err(napi::Error::from_reason("promise unavailable"));
    let error = super::ops::finish_close(
        &tokio::runtime::Handle::current(),
        Ok(async move {
            tx.send(()).unwrap();
            None
        }),
        made,
    )
    .unwrap_err();
    assert_eq!(error.reason, "promise unavailable");
    tokio::time::timeout(std::time::Duration::from_secs(2), rx)
        .await
        .unwrap()
        .unwrap();
}
