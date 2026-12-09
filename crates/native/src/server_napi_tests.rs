use super::ServerHandle;
use crate::server::ServerRuntimeState;
use crate::server_metrics::ServerMetrics;
use crate::server_tls::build_default_dev_resolver;
use std::sync::Arc;
use tokio::sync::watch;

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
            closed: false,
        },
    );
    assert_eq!(handle.port(), 9);
    handle
        .update_cert(cert_pem.clone(), key_pem.clone())
        .await
        .expect("update_cert");
    let tls_json = format!(
        r#"{{"certPem":{},"keyPem":{},"sni":[],"unknownSniPolicy":"reject"}}"#,
        serde_json::to_string(&cert_pem).unwrap(),
        serde_json::to_string(&key_pem).unwrap()
    );
    handle.update_tls(tls_json).await.expect("update_tls");
    let sni_json = format!(
        r#"[{{"serverName":"x.example","certPem":{},"keyPem":{}}}]"#,
        serde_json::to_string(&cert_pem).unwrap(),
        serde_json::to_string(&key_pem).unwrap()
    );
    handle
        .replace_sni_certs(sni_json)
        .await
        .expect("replace_sni");
    handle
        .upsert_sni_cert("y.example".into(), cert_pem.clone(), key_pem.clone())
        .await
        .expect("upsert");
    handle
        .set_unknown_sni_policy("default".into())
        .await
        .expect("policy");
    let snap = handle.tls_snapshot().expect("tls snap");
    assert!(snap.sni_server_names.contains(&"x.example".to_string()));
    assert_eq!(snap.unknown_sni_policy, "default");
    assert_eq!(
        handle.server_udp_send_buffer_bytes(),
        crate::server_udp_send_buffer_bytes()
            .expect("resolved knob")
            .unwrap_or(0) as u32
    );
    handle
        .remove_sni_cert("x.example".into())
        .await
        .expect("remove");
    let _ = handle.metrics_snapshot().expect("metrics");
    handle.close().await.expect("close");
}

#[test]
fn server_opts_congestion_control_maps_to_expected_controllers() {
    use crate::client::{
        congestion_controller_label, parse_congestion_control, CongestionControlMode,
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
    assert!(err.contains("E_INTERNAL"), "error must carry code: {err}");
}
