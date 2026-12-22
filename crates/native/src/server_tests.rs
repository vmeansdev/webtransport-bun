use super::{
    CloseDrainTiming, HandshakeDeadline, HandshakeTimedOut, ServerRuntimeState,
    ensure_explicit_default_cert, map_certificate_rotation_error, map_tls_material_rotation_error,
    map_tls_rotation_error, parse_sni_entries_json, parse_tls_resolver_config,
    parse_unknown_sni_policy, remove_sni_cert_state, replace_sni_certs_state, rotate_default_cert,
    rotate_tls_config, server_runtime_is_idle, set_unknown_sni_policy_state,
    tls_snapshot_from_state, upsert_sni_cert_state, wait_for_server_drain,
};
use crate::server_metrics::ServerMetrics;
use crate::server_tls::{TlsRefusal, UnknownSniPolicy, build_default_dev_resolver};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;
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

fn open_state(explicit_default_cert: bool) -> ServerRuntimeState {
    ServerRuntimeState {
        shutdown_tx: Some(tokio::sync::watch::channel(()).0),
        tls_resolver: build_default_dev_resolver().expect("dev resolver"),
        explicit_default_cert,
    }
}

#[test]
fn server_runtime_is_idle_requires_all_gauges_clear() {
    assert!(server_runtime_is_idle(0, 0, 0, 0, 0));
    assert!(!server_runtime_is_idle(1, 0, 0, 0, 0));
    assert!(!server_runtime_is_idle(0, 1, 0, 0, 0));
    assert!(!server_runtime_is_idle(0, 0, 1, 0, 0));
    assert!(!server_runtime_is_idle(0, 0, 0, 1, 0));
    // An unsettled N-API promise is the one gauge no abort can clear, so
    // it has to keep the server out of idle on its own.
    assert!(!server_runtime_is_idle(0, 0, 0, 0, 1));
    assert!(!server_runtime_is_idle(1, 1, 1, 1, 1));
}

#[test]
fn tls_error_mappers_preserve_stable_prefixes() {
    assert_eq!(
        map_tls_rotation_error(TlsRefusal::invalid_argument("bad json")).to_string(),
        "E_INVALID_ARGUMENT: tls rotation failed: bad json"
    );
    assert_eq!(
        map_tls_rotation_error(TlsRefusal::unsupported_argument("no caPem")).to_string(),
        "E_UNSUPPORTED_ARGUMENT: tls rotation failed: no caPem"
    );
    assert_eq!(
        map_tls_material_rotation_error("bad pem").to_string(),
        "E_TLS: tls rotation failed: bad pem"
    );
    assert_eq!(
        map_certificate_rotation_error("bad pem").to_string(),
        "E_TLS: certificate rotation failed: bad pem"
    );
}

#[test]
fn parse_unknown_sni_policy_defaults_and_rejects_unknown() {
    assert!(matches!(
        parse_unknown_sni_policy(None).unwrap(),
        UnknownSniPolicy::Reject
    ));
    assert!(matches!(
        parse_unknown_sni_policy(Some("reject")).unwrap(),
        UnknownSniPolicy::Reject
    ));
    assert!(matches!(
        parse_unknown_sni_policy(Some("default")).unwrap(),
        UnknownSniPolicy::Default
    ));
    let err = parse_unknown_sni_policy(Some("allow")).unwrap_err();
    assert_eq!(err.code, "E_INVALID_ARGUMENT");
    assert!(err.detail.contains("unknownSniPolicy"));
    assert!(err.detail.contains("allow"));
}

#[test]
fn parse_tls_resolver_config_accepts_default_only_and_rejects_bad_shapes() {
    let ok = parse_tls_resolver_config(
        r#"{"certPem":"CERT","keyPem":"KEY","sni":[],"unknownSniPolicy":"reject"}"#,
    )
    .unwrap();
    assert_eq!(ok.default_cert_pem, "CERT");
    assert_eq!(ok.default_key_pem, "KEY");
    assert!(ok.sni_certs.is_empty());
    assert!(matches!(ok.unknown_sni_policy, UnknownSniPolicy::Reject));

    let with_sni = parse_tls_resolver_config(
        r#"{"certPem":"CERT","keyPem":"KEY","sni":[{"serverName":"a.example","certPem":"C2","keyPem":"K2"}],"unknownSniPolicy":"default"}"#,
    )
    .unwrap();
    assert_eq!(with_sni.sni_certs.len(), 1);
    assert_eq!(with_sni.sni_certs[0].cert_pem, "C2");
    assert_eq!(with_sni.sni_certs[0].key_pem, "K2");
    assert_eq!(with_sni.sni_certs[0].server_name, "a.example");
    assert!(matches!(
        with_sni.unknown_sni_policy,
        UnknownSniPolicy::Default
    ));

    let ca_err =
        parse_tls_resolver_config(r#"{"certPem":"CERT","keyPem":"KEY","caPem":"CA","sni":[]}"#)
            .unwrap_err();
    assert_eq!(ca_err.code, "E_UNSUPPORTED_ARGUMENT");
    assert!(ca_err.detail.contains("caPem is not supported"));

    let sni_without_default = parse_tls_resolver_config(
        r#"{"certPem":"","keyPem":"","sni":[{"serverName":"a.example","certPem":"C2","keyPem":"K2"}]}"#,
    )
    .unwrap_err();
    assert_eq!(sni_without_default.code, "E_INVALID_ARGUMENT");
    assert!(
        sni_without_default
            .detail
            .contains("require non-empty default certPem/keyPem")
    );

    let bad_json = parse_tls_resolver_config("{not-json").unwrap_err();
    assert_eq!(bad_json.code, "E_INVALID_ARGUMENT");
    assert!(bad_json.detail.contains("invalid server tls JSON"));

    let empty_with_policy = parse_tls_resolver_config(
        r#"{"certPem":"","keyPem":"","sni":[],"unknownSniPolicy":"reject"}"#,
    )
    .unwrap_err();
    assert_eq!(empty_with_policy.code, "E_INVALID_ARGUMENT");
    assert!(
        empty_with_policy
            .detail
            .contains("require non-empty default certPem/keyPem")
    );

    let empty_key_with_sni = parse_tls_resolver_config(
        r#"{"certPem":"CERT","keyPem":"","sni":[{"serverName":"a.example","certPem":"C2","keyPem":"K2"}]}"#,
    )
    .unwrap_err();
    assert_eq!(empty_key_with_sni.code, "E_INVALID_ARGUMENT");
    assert!(
        empty_key_with_sni
            .detail
            .contains("require non-empty default certPem/keyPem")
    );
}

#[test]
fn parse_sni_entries_json_round_trips_entries() {
    let entries = parse_sni_entries_json(
        r#"[{"serverName":"one.example","certPem":"C1","keyPem":"K1"},{"serverName":"two.example","certPem":"C2","keyPem":"K2"}]"#,
    )
    .unwrap();
    assert_eq!(entries.len(), 2);
    assert_eq!(entries[0].server_name, "one.example");
    assert_eq!(entries[0].cert_pem, "C1");
    assert_eq!(entries[0].key_pem, "K1");
    assert_eq!(entries[1].server_name, "two.example");
    assert_eq!(entries[1].cert_pem, "C2");
    assert_eq!(entries[1].key_pem, "K2");

    let err = parse_sni_entries_json("null").unwrap_err();
    assert_eq!(err.code, "E_INVALID_ARGUMENT");
    assert!(err.detail.contains("invalid server SNI JSON"));
}

#[test]
fn ensure_explicit_default_cert_requires_non_empty_default() {
    let (shutdown_tx, _shutdown_rx) = watch::channel(());
    // Gate only checks the explicit_default_cert flag; resolver is unused.
    let resolver = build_default_dev_resolver().expect("dev resolver");
    let missing = ServerRuntimeState {
        shutdown_tx: Some(shutdown_tx),
        tls_resolver: Arc::clone(&resolver),
        explicit_default_cert: false,
    };
    let err = ensure_explicit_default_cert(&missing).unwrap_err();
    assert!(
        err.to_string()
            .starts_with("E_INVALID_ARGUMENT: tls rotation failed: SNI management requires")
    );

    let present = ServerRuntimeState {
        shutdown_tx: Some(tokio::sync::watch::channel(()).0),
        tls_resolver: resolver,
        explicit_default_cert: true,
    };
    assert!(ensure_explicit_default_cert(&present).is_ok());
}

#[test]
fn tls_rotation_helpers_manage_sni_and_reject_closed_server() {
    let (cert_pem, key_pem) = self_signed_pem();
    let mut state = open_state(false);

    rotate_default_cert(&mut state, &cert_pem, &key_pem).expect("rotate default");
    assert!(state.explicit_default_cert);

    let tls_json = format!(
        r#"{{"certPem":{},"keyPem":{},"sni":[],"unknownSniPolicy":"default"}}"#,
        serde_json::to_string(&cert_pem).unwrap(),
        serde_json::to_string(&key_pem).unwrap()
    );
    rotate_tls_config(&mut state, &tls_json).expect("rotate tls");

    let sni_json = format!(
        r#"[{{"serverName":"a.example","certPem":{},"keyPem":{}}},{{"serverName":"b.example","certPem":{},"keyPem":{}}}]"#,
        serde_json::to_string(&cert_pem).unwrap(),
        serde_json::to_string(&key_pem).unwrap(),
        serde_json::to_string(&cert_pem).unwrap(),
        serde_json::to_string(&key_pem).unwrap()
    );
    replace_sni_certs_state(&state, &sni_json).expect("replace sni");
    upsert_sni_cert_state(&state, "c.example", &cert_pem, &key_pem).expect("upsert");
    set_unknown_sni_policy_state(&state, "reject").expect("policy");
    let snap = tls_snapshot_from_state(&state).expect("snapshot");
    assert_eq!(
        snap.sni_server_names,
        ["a.example", "b.example", "c.example"]
    );
    assert_eq!(snap.unknown_sni_policy, "reject");
    remove_sni_cert_state(&state, "a.example").expect("remove");
    assert_eq!(sni_names(&state), ["b.example", "c.example"]);
    let err = remove_sni_cert_state(&state, "missing.example").unwrap_err();
    assert!(
        err.to_string()
            .starts_with("E_INVALID_ARGUMENT: tls rotation failed: unknown serverName")
    );

    state.shutdown_tx = None;
    let closed = rotate_default_cert(&mut state, &cert_pem, &key_pem).unwrap_err();
    assert!(closed.to_string().starts_with("E_SESSION_CLOSED"));
}

#[test]
fn replace_sni_without_explicit_default_is_rejected() {
    let (cert_pem, key_pem) = self_signed_pem();
    let state = open_state(false);
    let sni_json = format!(
        r#"[{{"serverName":"a.example","certPem":{},"keyPem":{}}}]"#,
        serde_json::to_string(&cert_pem).unwrap(),
        serde_json::to_string(&key_pem).unwrap()
    );
    let err = replace_sni_certs_state(&state, &sni_json).unwrap_err();
    assert!(
        err.to_string()
            .starts_with("E_INVALID_ARGUMENT: tls rotation failed: SNI management requires")
    );
}

#[test]
fn tls_helper_error_paths_surface_stable_codes() {
    let (cert_pem, key_pem) = self_signed_pem();
    let mut state = open_state(true);

    let bad_cert = rotate_default_cert(&mut state, "not-a-cert", "not-a-key").unwrap_err();
    assert!(
        bad_cert
            .to_string()
            .starts_with("E_TLS: certificate rotation failed:")
    );

    let bad_tls = rotate_tls_config(&mut state, "{not-json").unwrap_err();
    assert!(
        bad_tls
            .to_string()
            .starts_with("E_INVALID_ARGUMENT: tls rotation failed:")
    );

    let bad_sni_json = replace_sni_certs_state(&state, "null").unwrap_err();
    assert!(
        bad_sni_json
            .to_string()
            .starts_with("E_INVALID_ARGUMENT: tls rotation failed:")
    );

    let bad_wildcard = format!(
        r#"[{{"serverName":"*","certPem":{},"keyPem":{}}}]"#,
        serde_json::to_string(&cert_pem).unwrap(),
        serde_json::to_string(&key_pem).unwrap()
    );
    let wildcard_err = replace_sni_certs_state(&state, &bad_wildcard).unwrap_err();
    assert!(
        wildcard_err
            .to_string()
            .starts_with("E_INVALID_ARGUMENT: tls rotation failed:")
    );

    let dup = format!(
        r#"[{{"serverName":"A.example","certPem":{},"keyPem":{}}},{{"serverName":"a.example","certPem":{},"keyPem":{}}}]"#,
        serde_json::to_string(&cert_pem).unwrap(),
        serde_json::to_string(&key_pem).unwrap(),
        serde_json::to_string(&cert_pem).unwrap(),
        serde_json::to_string(&key_pem).unwrap()
    );
    let dup_err = replace_sni_certs_state(&state, &dup).unwrap_err();
    assert!(
        dup_err
            .to_string()
            .starts_with("E_INVALID_ARGUMENT: tls rotation failed: duplicate serverName")
    );

    let bad_upsert =
        upsert_sni_cert_state(&state, "z.example", "not-a-cert", "not-a-key").unwrap_err();
    assert!(
        bad_upsert
            .to_string()
            .starts_with("E_TLS: tls rotation failed:")
    );

    let bad_policy = set_unknown_sni_policy_state(&state, "allow").unwrap_err();
    assert!(
        bad_policy
            .to_string()
            .starts_with("E_INVALID_ARGUMENT: tls rotation failed:")
    );
}

#[test]
fn replace_sni_rejects_invalid_pem_for_valid_names() {
    let state = open_state(true);
    let err = replace_sni_certs_state(
        &state,
        r#"[{"serverName":"ok.example","certPem":"nope","keyPem":"nope"}]"#,
    )
    .unwrap_err();
    assert!(err.to_string().starts_with("E_TLS: tls rotation failed:"));
}

#[test]
fn rotate_tls_config_rejects_invalid_pem_after_json_parse() {
    let mut state = open_state(false);
    let err = rotate_tls_config(
        &mut state,
        r#"{"certPem":"nope","keyPem":"nope","sni":[],"unknownSniPolicy":"reject"}"#,
    )
    .unwrap_err();
    assert!(err.to_string().starts_with("E_TLS: tls rotation failed:"));
}

const EC_CERT_PEM: &str = include_str!("../tests/fixtures/tls/ec-cert.pem");
const EC_OTHER_SEC1_KEY_PEM: &str = include_str!("../tests/fixtures/tls/ec-other-sec1.pem");

#[test]
fn rotation_reports_e_tls_for_every_invalid_material_shape() {
    let (cert_pem, key_pem) = self_signed_pem();
    let mut state = open_state(true);
    let shapes: [(&str, &str); 4] = [
        ("not-a-cert", "not-a-key"),
        ("", ""),
        (EC_CERT_PEM, EC_OTHER_SEC1_KEY_PEM),
        (
            &cert_pem,
            "-----BEGIN PRIVATE KEY-----\nAAAA\n-----END PRIVATE KEY-----\n",
        ),
    ];
    for (cert, key) in shapes {
        let direct = rotate_default_cert(&mut state, cert, key).unwrap_err();
        assert!(
            direct
                .to_string()
                .starts_with("E_TLS: certificate rotation failed:"),
            "default: {}",
            direct
        );
        let upsert = upsert_sni_cert_state(&state, "a.example", cert, key).unwrap_err();
        assert!(
            upsert
                .to_string()
                .starts_with("E_TLS: tls rotation failed:"),
            "upsert: {}",
            upsert
        );
        let entry = format!(
            r#"[{{"serverName":"a.example","certPem":{},"keyPem":{}}}]"#,
            serde_json::to_string(cert).unwrap(),
            serde_json::to_string(key).unwrap()
        );
        let replace = replace_sni_certs_state(&state, &entry).unwrap_err();
        assert!(
            replace
                .to_string()
                .starts_with("E_TLS: tls rotation failed:"),
            "replace: {}",
            replace
        );
        let all = format!(
            r#"{{"certPem":{},"keyPem":{},"sni":[]}}"#,
            serde_json::to_string(cert).unwrap(),
            serde_json::to_string(key).unwrap()
        );
        let tls = rotate_tls_config(&mut state, &all).unwrap_err();
        assert!(
            tls.to_string().starts_with("E_TLS: tls rotation failed:"),
            "tls default: {}",
            tls
        );
        let sni_entry = format!(
            r#"{{"certPem":{},"keyPem":{},"sni":[{{"serverName":"a.example","certPem":{},"keyPem":{}}}]}}"#,
            serde_json::to_string(&cert_pem).unwrap(),
            serde_json::to_string(&key_pem).unwrap(),
            serde_json::to_string(cert).unwrap(),
            serde_json::to_string(key).unwrap()
        );
        let tls_sni = rotate_tls_config(&mut state, &sni_entry).unwrap_err();
        assert!(
            tls_sni
                .to_string()
                .starts_with("E_TLS: tls rotation failed:"),
            "tls sni entry: {}",
            tls_sni
        );
    }
}

#[test]
fn rotation_material_errors_match_create_server_classification() {
    // createServer builds its resolver with the same parser and reports
    // any failure as E_TLS; rotation must agree for the same input.
    let create = crate::server_tls::build_live_resolver_from_pem("nope", "nope");
    let parse_error = create.expect_err("bad PEM");
    let refusal =
        crate::server_tls::build_live_resolver_from_config(&crate::server_tls::ResolverConfig {
            default_cert_pem: "nope".into(),
            default_key_pem: "nope".into(),
            sni_certs: vec![],
            unknown_sni_policy: UnknownSniPolicy::Default,
        })
        .expect_err("create must reject bad PEM");
    assert_eq!(refusal.code, "E_TLS");
    assert_eq!(refusal.detail, parse_error);
    let mut state = open_state(true);
    let rotate = rotate_default_cert(&mut state, "nope", "nope").unwrap_err();
    assert_eq!(rotate.to_string().split_once(':').unwrap().0, refusal.code);
}

/// An upsert stores the name it validated, so the canonical form removes it,
/// and a request bad in both name and certificate reports the name.
#[test]
fn sni_upsert_stores_the_validated_name_and_checks_it_first() {
    let (cert_pem, key_pem) = self_signed_pem();
    let state = open_state(true);
    upsert_sni_cert_state(&state, " Example.COM.", &cert_pem, &key_pem).expect("upsert");
    assert_eq!(sni_names(&state), ["example.com"]);
    remove_sni_cert_state(&state, "example.com").expect("remove by the canonical name");
    assert!(sni_names(&state).is_empty());
    let both_bad = upsert_sni_cert_state(&state, "*", "not-a-cert", "not-a-key").unwrap_err();
    assert!(
        both_bad.to_string().starts_with("E_INVALID_ARGUMENT:"),
        "the certificate was checked before the name: {}",
        both_bad
    );
}

#[test]
fn rotation_reports_malformed_requests_as_invalid_argument() {
    let (cert_pem, key_pem) = self_signed_pem();
    let state = open_state(true);
    let unknown = remove_sni_cert_state(&state, "missing.example").unwrap_err();
    assert!(
        unknown
            .to_string()
            .starts_with("E_INVALID_ARGUMENT: tls rotation failed: unknown serverName")
    );
    let rules: serde_json::Value =
        serde_json::from_str(include_str!("../../conformance/sni-server-names.json"))
            .expect("sni rules fixture");
    for row in rules["unknownRemovals"].as_array().expect("rows") {
        let err = remove_sni_cert_state(&state, row["remove"].as_str().unwrap()).unwrap_err();
        assert_eq!(
            err.to_string(),
            format!(
                "E_INVALID_ARGUMENT: tls rotation failed: {}",
                row["detail"].as_str().unwrap()
            )
        );
    }
    let bad_name = remove_sni_cert_state(&state, "*").unwrap_err();
    assert!(bad_name.to_string().starts_with("E_INVALID_ARGUMENT:"));
    let bad_upsert_name = upsert_sni_cert_state(&state, "*", &cert_pem, &key_pem).unwrap_err();
    assert!(
        bad_upsert_name
            .to_string()
            .starts_with("E_INVALID_ARGUMENT:")
    );
    let no_default = open_state(false);
    for err in [
        replace_sni_certs_state(&no_default, "[]").unwrap_err(),
        upsert_sni_cert_state(&no_default, "a.example", &cert_pem, &key_pem).unwrap_err(),
        remove_sni_cert_state(&no_default, "a.example").unwrap_err(),
        set_unknown_sni_policy_state(&no_default, "reject").unwrap_err(),
    ] {
        assert!(
            err.to_string()
                .starts_with("E_INVALID_ARGUMENT: tls rotation failed:")
        );
    }
    let mut closed = open_state(true);
    closed.shutdown_tx = None;
    let err = rotate_default_cert(&mut closed, "nope", "nope").unwrap_err();
    assert!(err.to_string().starts_with("E_SESSION_CLOSED"));
    let mut conf = open_state(true);
    let err =
        rotate_tls_config(&mut conf, r#"{"certPem":"x","keyPem":"y","caPem":"CA"}"#).unwrap_err();
    assert!(
        err.to_string()
            .starts_with("E_UNSUPPORTED_ARGUMENT: tls rotation failed:")
    );
}

#[test]
fn create_server_config_refusals_use_the_same_codes_as_rotation() {
    use crate::server_tls::{
        ResolverConfig, SniCertConfig, UnknownSniPolicy, build_live_resolver_from_config,
    };
    let (cert_pem, key_pem) = self_signed_pem();
    let config = |cert: &str, key: &str, name: &str| ResolverConfig {
        default_cert_pem: cert.to_string(),
        default_key_pem: key.to_string(),
        sni_certs: vec![SniCertConfig {
            server_name: name.to_string(),
            cert_pem: cert_pem.clone(),
            key_pem: key_pem.clone(),
        }],
        unknown_sni_policy: UnknownSniPolicy::Reject,
    };
    let material = build_live_resolver_from_config(&config("nope", "nope", "a.example"))
        .expect_err("material refusal");
    assert_eq!(material.code, "E_TLS");
    let bad_name = build_live_resolver_from_config(&config(&cert_pem, &key_pem, "*"))
        .expect_err("name refusal");
    assert_eq!(bad_name.code, "E_INVALID_ARGUMENT");
    assert!(
        parse_tls_resolver_config(r#"{"certPem":"","keyPem":"","unknownSniPolicy":"default"}"#)
            .unwrap_err()
            .to_string()
            .starts_with("E_INVALID_ARGUMENT:")
    );
}

#[test]
fn sni_map_over_the_entry_cap_is_refused_as_limit_exceeded() {
    use crate::server_tls::{
        MAX_SNI_ENTRIES, ResolverConfig, SniCertConfig, UnknownSniPolicy,
        build_live_resolver_from_config,
    };
    let (cert_pem, key_pem) = self_signed_pem();
    let entry = |i: usize| {
        serde_json::json!({
            "serverName": format!("host{i}.example"),
            "certPem": cert_pem,
            "keyPem": key_pem,
        })
    };
    let over: Vec<_> = (0..MAX_SNI_ENTRIES + 1).map(entry).collect();
    let over_json = serde_json::to_string(&over).unwrap();
    let limit = "E_LIMIT_EXCEEDED: tls rotation failed:";

    let mut state = open_state(true);
    assert!(
        replace_sni_certs_state(&state, &over_json)
            .unwrap_err()
            .to_string()
            .starts_with(limit)
    );
    let tls_json = serde_json::json!({
        "certPem": cert_pem, "keyPem": key_pem, "sni": over,
    })
    .to_string();
    assert!(
        rotate_tls_config(&mut state, &tls_json)
            .unwrap_err()
            .to_string()
            .starts_with(limit)
    );
    assert!(
        tls_snapshot_from_state(&state)
            .unwrap()
            .sni_server_names
            .is_empty()
    );

    let config = ResolverConfig {
        default_cert_pem: cert_pem.clone(),
        default_key_pem: key_pem.clone(),
        sni_certs: (0..MAX_SNI_ENTRIES + 1)
            .map(|i| SniCertConfig {
                server_name: format!("host{i}.example"),
                cert_pem: cert_pem.clone(),
                key_pem: key_pem.clone(),
            })
            .collect(),
        unknown_sni_policy: UnknownSniPolicy::Reject,
    };
    let refused = build_live_resolver_from_config(&config).expect_err("createServer cap refusal");
    assert_eq!(refused.code, "E_LIMIT_EXCEEDED");

    // Exactly at the cap is accepted; a new name then overflows it, while
    // replacing an existing name or swapping via remove stays allowed.
    assert_eq!(MAX_SNI_ENTRIES, 1024);
    let full: Vec<_> = (0..MAX_SNI_ENTRIES).map(entry).collect();
    replace_sni_certs_state(&state, &serde_json::to_string(&full).unwrap())
        .expect("fill to the cap");
    let before = sni_names(&state);
    let overflow =
        upsert_sni_cert_state(&state, "overflow.example", &cert_pem, &key_pem).unwrap_err();
    assert!(overflow.to_string().starts_with(limit));
    assert_eq!(sni_names(&state), before);
    upsert_sni_cert_state(&state, "HOST0.example", &cert_pem, &key_pem)
        .expect("replacing an existing name stays at the cap");
    remove_sni_cert_state(&state, "host1.example").expect("remove");
    upsert_sni_cert_state(&state, "overflow.example", &cert_pem, &key_pem)
        .expect("room after a removal");
}

#[test]
fn a_half_specified_cert_key_pair_is_a_malformed_request() {
    let (cert_pem, key_pem) = self_signed_pem();
    let cert = serde_json::to_string(&cert_pem).unwrap();
    let key = serde_json::to_string(&key_pem).unwrap();
    // Cases are labelled so a failure never prints the PEM material.
    for (case, json) in [
        ("key empty", format!(r#"{{"certPem":{cert},"keyPem":""}}"#)),
        ("cert empty", format!(r#"{{"certPem":"","keyPem":{key}}}"#)),
        (
            "cert blank",
            format!(r#"{{"certPem":"  ","keyPem":{key}}}"#),
        ),
    ] {
        let err = parse_tls_resolver_config(&json).unwrap_err();
        assert_eq!(err.code, "E_INVALID_ARGUMENT", "{case}");
        assert!(
            err.detail.contains("both be set or both omitted"),
            "{}",
            err.detail
        );
        let mut state = open_state(true);
        assert!(
            rotate_tls_config(&mut state, &json)
                .unwrap_err()
                .to_string()
                .starts_with("E_INVALID_ARGUMENT:")
        );
    }
    // Both empty: a self-signed certificate is served only when asked for.
    let unasked = parse_tls_resolver_config(r#"{"certPem":"","keyPem":""}"#).unwrap_err();
    assert_eq!(unasked.code, "E_TLS");
    assert!(unasked.detail.contains("selfSigned"), "{unasked}");
    assert!(parse_tls_resolver_config(r#"{"certPem":"","keyPem":"","selfSigned":true}"#).is_ok());
    let both =
        parse_tls_resolver_config(r#"{"certPem":"C","keyPem":"K","selfSigned":true}"#).unwrap_err();
    assert_eq!(both.code, "E_INVALID_ARGUMENT");

    let mut state = open_state(true);
    for (cert, key) in [(cert_pem.as_str(), ""), ("", key_pem.as_str())] {
        let err = rotate_default_cert(&mut state, cert, key).unwrap_err();
        assert!(
            err.to_string().starts_with("E_INVALID_ARGUMENT:"),
            "{}",
            err.to_string()
        );
    }
}

#[test]
fn sni_helpers_reject_closed_server() {
    let (cert_pem, key_pem) = self_signed_pem();
    let mut state = open_state(true);
    state.shutdown_tx = None;
    assert!(
        replace_sni_certs_state(&state, "[]")
            .unwrap_err()
            .to_string()
            .starts_with("E_SESSION_CLOSED")
    );
    assert!(
        upsert_sni_cert_state(&state, "a.example", &cert_pem, &key_pem)
            .unwrap_err()
            .to_string()
            .starts_with("E_SESSION_CLOSED")
    );
    assert!(
        remove_sni_cert_state(&state, "a.example")
            .unwrap_err()
            .to_string()
            .starts_with("E_SESSION_CLOSED")
    );
    assert!(
        set_unknown_sni_policy_state(&state, "reject")
            .unwrap_err()
            .to_string()
            .starts_with("E_SESSION_CLOSED")
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn wait_for_server_drain_aborts_tracked_tasks() {
    use crate::spawn_tracked::{TaskKind, spawn_tracked};
    let server_id = u64::MAX - 24;
    let metrics = Arc::new(ServerMetrics::default());
    spawn_tracked(
        Arc::clone(&metrics),
        server_id,
        TaskKind::Session,
        crate::panic_guard::PanicScope::Server(server_id),
        async {
            tokio::time::sleep(Duration::from_secs(30)).await;
        },
    );
    assert_eq!(crate::spawn_tracked::server_task_count(server_id), 1);
    // Keep a stale sessions gauge so abort alone cannot clear idle.
    metrics.sessions_active.store(1, Ordering::SeqCst);
    let result = wait_for_server_drain(
        &metrics,
        server_id,
        CloseDrainTiming {
            grace_period: Duration::ZERO,
            abort_period: Duration::ZERO,
            poll_interval: Duration::from_millis(1),
            socket_release: Duration::from_secs(1),
        },
        &None,
    )
    .await
    .expect("stale gauge after abort must time out");
    assert!(result.starts_with("E_BACKPRESSURE_TIMEOUT:"));
    assert!(
        result
            .split_whitespace()
            .any(|field| field == "abortedTasks=1")
    );
    assert_eq!(crate::spawn_tracked::server_task_count(server_id), 0);
    tokio::time::timeout(Duration::from_secs(2), async {
        while metrics.session_tasks_active.load(Ordering::Acquire) != 0 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("aborted session task releases its gauge");
    assert!(
        result
            .split_whitespace()
            .any(|field| field == "sessionsActive=1")
    );
}

#[test]
fn close_drain_timing_production_values_are_stable() {
    let timing = CloseDrainTiming::production();
    assert_eq!(timing.grace_period, Duration::from_secs(5));
    assert_eq!(timing.abort_period, Duration::from_secs(5));
    assert_eq!(timing.poll_interval, Duration::from_millis(50));
    assert_eq!(timing.socket_release, Duration::from_secs(1));
}

fn hold_socket(metrics: &ServerMetrics) -> Arc<()> {
    let token = Arc::new(());
    metrics.udp_socket.record_token(&token);
    token
}

#[tokio::test(start_paused = true)]
async fn a_clean_close_waits_for_the_socket_at_most_its_limit_and_notes_it_once() {
    let metrics = ServerMetrics::default();
    let _held = hold_socket(&metrics);
    let (tx, mut rx) = tokio::sync::mpsc::channel(8);
    let started = tokio::time::Instant::now();
    let result = wait_for_server_drain(
        &metrics,
        u64::MAX - 40,
        CloseDrainTiming::production(),
        &Some(tx),
    )
    .await;
    assert_eq!(result, None, "a held socket is not an error");
    let waited = started.elapsed();
    assert!(
        waited >= Duration::from_secs(1) && waited < Duration::from_millis(1100),
        "the socket wait lasts its 1 s limit: {waited:?}"
    );
    let note: crate::LogEvent = rx.try_recv().expect("one note");
    assert_eq!(
        (note.level.as_str(), note.msg.as_str()),
        ("debug", crate::server::SOCKET_HELD_LOG)
    );
    assert!(rx.try_recv().is_err(), "noted once");
}

#[tokio::test(start_paused = true)]
async fn a_clean_close_returns_at_the_poll_after_the_socket_goes() {
    let metrics = Arc::new(ServerMetrics::default());
    let held = hold_socket(&metrics);
    let started = tokio::time::Instant::now();
    let drain = tokio::spawn({
        let metrics = Arc::clone(&metrics);
        async move {
            wait_for_server_drain(
                &metrics,
                u64::MAX - 41,
                CloseDrainTiming::production(),
                &None,
            )
            .await
        }
    });
    tokio::time::sleep(Duration::from_millis(120)).await;
    assert!(!drain.is_finished(), "waits while the socket is held");
    drop(held);
    assert_eq!(drain.await.expect("join"), None);
    assert!(
        started.elapsed() <= Duration::from_millis(200),
        "{:?}",
        started.elapsed()
    );
}

#[tokio::test(start_paused = true)]
async fn the_socket_wait_never_outlasts_the_current_phase_deadline() {
    let metrics = ServerMetrics::default();
    let _held = hold_socket(&metrics);
    let started = tokio::time::Instant::now();
    let timing = CloseDrainTiming {
        grace_period: Duration::from_millis(300),
        ..CloseDrainTiming::production()
    };
    assert_eq!(
        wait_for_server_drain(&metrics, u64::MAX - 42, timing, &None).await,
        None
    );
    let waited = started.elapsed();
    assert!(
        waited >= Duration::from_millis(300) && waited < Duration::from_millis(400),
        "the socket wait ends at the phase deadline: {waited:?}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn after_an_abort_close_returns_at_the_first_idle_poll_without_the_socket_wait() {
    use crate::spawn_tracked::{TaskKind, spawn_tracked};
    let server_id = u64::MAX - 43;
    let metrics = Arc::new(ServerMetrics::default());
    let _held = hold_socket(&metrics);
    spawn_tracked(
        Arc::clone(&metrics),
        server_id,
        TaskKind::Session,
        crate::panic_guard::PanicScope::Server(server_id),
        async {
            tokio::time::sleep(Duration::from_secs(30)).await;
        },
    );
    let started = std::time::Instant::now();
    let result = wait_for_server_drain(
        &metrics,
        server_id,
        CloseDrainTiming {
            grace_period: Duration::ZERO,
            abort_period: Duration::from_secs(5),
            poll_interval: Duration::from_millis(1),
            socket_release: Duration::from_secs(1),
        },
        &None,
    )
    .await;
    assert_eq!(result, None);
    assert!(
        started.elapsed() < Duration::from_millis(500),
        "an abort close skips the socket wait: {:?}",
        started.elapsed()
    );
}

#[tokio::test(start_paused = true)]
async fn wait_for_server_drain_returns_immediately_when_already_idle() {
    let started = tokio::time::Instant::now();
    let server_id = u64::MAX - 2;
    let metrics = ServerMetrics::default();
    let result = wait_for_server_drain(
        &metrics,
        server_id,
        CloseDrainTiming {
            grace_period: Duration::from_secs(5),
            abort_period: Duration::from_secs(5),
            poll_interval: Duration::from_millis(50),
            socket_release: Duration::from_secs(1),
        },
        &None,
    )
    .await;
    assert_eq!(started.elapsed(), Duration::ZERO);
    assert!(result.is_none());
}

#[tokio::test(start_paused = true)]
async fn wait_for_server_drain_clears_when_gauges_drop_during_grace() {
    let started = tokio::time::Instant::now();
    let server_id = u64::MAX - 3;
    let metrics = Arc::new(ServerMetrics::default());
    metrics.sessions_active.store(1, Ordering::SeqCst);
    let metrics_c = Arc::clone(&metrics);
    tokio::spawn(async move {
        // Release between polls so neither timer can win a tie.
        tokio::time::sleep(Duration::from_millis(13)).await;
        metrics_c.sessions_active.store(0, Ordering::SeqCst);
    });
    let result = wait_for_server_drain(
        &metrics,
        server_id,
        CloseDrainTiming {
            grace_period: Duration::from_millis(200),
            abort_period: Duration::from_millis(200),
            poll_interval: Duration::from_millis(5),
            socket_release: Duration::from_secs(1),
        },
        &None,
    )
    .await;
    assert_eq!(started.elapsed(), Duration::from_millis(15));
    assert!(result.is_none());
}

#[tokio::test(flavor = "current_thread")]
async fn stale_gauges_without_tracked_tasks_time_out_after_abort_phase() {
    let server_id = u64::MAX - 1;
    let metrics = ServerMetrics::default();
    metrics.session_tasks_active.store(1, Ordering::Relaxed);
    metrics.stream_tasks_active.store(2, Ordering::Relaxed);
    metrics.sessions_active.store(3, Ordering::Relaxed);
    assert_eq!(crate::spawn_tracked::server_task_count(server_id), 0);

    let result = tokio::time::timeout(
        Duration::from_millis(100),
        wait_for_server_drain(
            &metrics,
            server_id,
            CloseDrainTiming {
                grace_period: Duration::ZERO,
                abort_period: Duration::ZERO,
                poll_interval: Duration::from_millis(1),
                socket_release: Duration::from_secs(1),
            },
            &None,
        ),
    )
    .await
    .expect("close drain must have a bounded abort phase")
    .expect("stale gauges must return a stable timeout diagnostic");

    assert!(result.starts_with("E_BACKPRESSURE_TIMEOUT:"));
    assert!(
        result
            .split_whitespace()
            .any(|field| field == "sessionsActive=3")
    );
    assert!(
        result
            .split_whitespace()
            .any(|field| field == "sessionTasksActive=1")
    );
    assert!(
        result
            .split_whitespace()
            .any(|field| field == "streamTasksActive=2")
    );
    assert!(
        result
            .split_whitespace()
            .any(|field| field == "trackedTasksActive=0")
    );
    assert!(
        result
            .split_whitespace()
            .any(|field| field == "abortedTasks=0")
    );
    assert!(
        result
            .split_whitespace()
            .any(|field| field == "acceptTasksActive=0")
    );
    assert!(
        result
            .split_whitespace()
            .any(|field| field == "asyncOpsPending=0")
    );
    assert!(
        result
            .split_whitespace()
            .any(|field| field == "asyncOps=[none]")
    );
}

#[tokio::test(start_paused = true)]
async fn drain_waits_for_accept_exit_after_abort_handle_removal() {
    // Removing the abort handle precedes cancellation completing. The task
    // guard still owns the endpoint during this interval.
    let metrics = ServerMetrics::default();
    let owner = u64::MAX - 870;
    metrics.accept_tasks_active.store(1, Ordering::SeqCst);
    let timing = CloseDrainTiming::production();
    let started = tokio::time::Instant::now();
    let error = tokio::time::timeout(
        Duration::from_secs(11),
        wait_for_server_drain(&metrics, owner, timing, &None),
    )
    .await
    .expect("drain must finish within both phases")
    .expect("a live accept task alone prevents shutdown");
    assert_eq!(started.elapsed(), Duration::from_secs(10));
    assert!(error.starts_with("E_BACKPRESSURE_TIMEOUT:"));
    assert!(
        error
            .split_whitespace()
            .any(|field| field == "acceptTasksActive=1")
    );
    assert!(
        error
            .split_whitespace()
            .any(|field| field == "trackedTasksActive=0")
    );

    metrics.accept_tasks_active.store(0, Ordering::SeqCst);
    assert_eq!(
        tokio::time::timeout(
            Duration::from_millis(1),
            wait_for_server_drain(&metrics, owner, timing, &None)
        )
        .await,
        Ok(None)
    );
}

#[tokio::test(start_paused = true)]
async fn drain_reports_pending_operations_by_lane_until_last_guard_drops() {
    use crate::async_ops::{AsyncOpGuard, AsyncOpKind, owner_ops};
    let owner = u64::MAX - 871;
    let metrics = ServerMetrics::default();
    let ops = owner_ops(owner);
    let datagram = AsyncOpGuard::new(&ops, AsyncOpKind::Datagram);
    let streams = [(); 2].map(|_| AsyncOpGuard::new(&ops, AsyncOpKind::Stream));
    let lifecycle = [(); 3].map(|_| AsyncOpGuard::new(&ops, AsyncOpKind::Lifecycle));
    let drain = || {
        tokio::time::timeout(
            Duration::from_secs(11),
            wait_for_server_drain(&metrics, owner, CloseDrainTiming::production(), &None),
        )
    };
    let error = drain()
        .await
        .expect("bounded drain")
        .expect("pending promises prevent shutdown");
    assert!(error.starts_with("E_BACKPRESSURE_TIMEOUT:"));
    assert!(
        error
            .split_whitespace()
            .any(|field| field == "asyncOpsPending=6")
    );
    assert!(error.contains("asyncOps=[datagram=1 stream=2 lifecycle=3]"));
    drop((streams, lifecycle));
    let remaining = drain()
        .await
        .expect("bounded drain")
        .expect("one pending promise still prevents shutdown");
    assert!(
        remaining
            .split_whitespace()
            .any(|field| field == "asyncOpsPending=1")
    );
    assert!(remaining.contains("asyncOps=[datagram=1]"));
    drop(datagram);
    assert_eq!(drain().await, Ok(None));
}

struct SlotGuard(Arc<ServerMetrics>);

impl Drop for SlotGuard {
    fn drop(&mut self) {
        self.0.release_handshake();
    }
}

// A step that never finishes, holding a handshake slot the way the
// incoming-session task does. Expiry must drop it, slot included.
#[tokio::test(start_paused = true)]
async fn handshake_deadline_drops_a_stalled_step_and_its_slot() {
    let metrics = Arc::new(ServerMetrics::default());
    assert!(metrics.try_acquire_handshake(1));
    assert_eq!(metrics.handshakes_in_flight.load(Ordering::Acquire), 1);
    assert!(!metrics.try_acquire_handshake(1));
    let guard = SlotGuard(Arc::clone(&metrics));
    let deadline = HandshakeDeadline::start(500);

    let result = tokio::time::timeout(
        Duration::from_secs(1),
        deadline.bound(async move {
            let _guard = guard;
            std::future::pending::<()>().await
        }),
    )
    .await
    .expect("stalled handshake must expire within its own deadline");

    assert_eq!(result, Err(HandshakeTimedOut));
    assert_eq!(deadline.elapsed(), Duration::from_millis(500));
    assert_eq!(metrics.handshakes_in_flight.load(Ordering::Acquire), 0);
    assert!(metrics.try_acquire_handshake(1));
    metrics.release_handshake();
}

// Steps share one budget: a step after a slow one gets only the remainder,
// so the whole handshake ends at the deadline, not at twice it.
#[tokio::test(start_paused = true)]
async fn handshake_deadline_is_shared_across_steps() {
    let deadline = HandshakeDeadline::start(1_000);

    let first = deadline
        .bound(tokio::time::sleep(Duration::from_millis(700)))
        .await;
    assert_eq!(first, Ok(()));
    let second = deadline
        .bound(tokio::time::sleep(Duration::from_millis(700)))
        .await;

    assert_eq!(second, Err(HandshakeTimedOut));
    assert_eq!(deadline.elapsed(), Duration::from_millis(1_000));
}

// Latency is read from the connection's arrival, so it includes the time
// before the last step started, not just the last step.
#[tokio::test(start_paused = true)]
async fn handshake_elapsed_spans_every_step() {
    let deadline = HandshakeDeadline::start(10_000);
    tokio::time::sleep(Duration::from_millis(40)).await;
    let value = deadline.bound(async { 7 }).await;
    assert_eq!(value, Ok(7));
    tokio::time::sleep(Duration::from_millis(2)).await;
    assert_eq!(deadline.elapsed(), Duration::from_millis(42));
}

#[tokio::test(start_paused = true)]
async fn handshake_deadline_saturates_an_unrepresentable_budget() {
    let deadline = HandshakeDeadline::start(u64::MAX);
    let result = deadline
        .bound(tokio::time::sleep(Duration::from_secs(3_600)))
        .await;
    assert_eq!(result, Ok(()));
}

fn entry_json(name: &str, cert: &str, key: &str) -> serde_json::Value {
    serde_json::json!({ "serverName": name, "certPem": cert, "keyPem": key })
}

fn sni_names(state: &ServerRuntimeState) -> Vec<String> {
    tls_snapshot_from_state(state).unwrap().sni_server_names
}

fn patch(state: &mut ServerRuntimeState, value: serde_json::Value) -> crate::error::WtResult<()> {
    rotate_tls_config(state, &value.to_string())
}

/// A server holding `a.example` and `b.example` with policy `default`.
fn seeded_state() -> (ServerRuntimeState, String, String) {
    let (cert, key) = self_signed_pem();
    let mut state = open_state(false);
    patch(
        &mut state,
        serde_json::json!({
            "certPem": cert, "keyPem": key, "unknownSniPolicy": "default",
            "sni": [entry_json("a.example", &cert, &key), entry_json("b.example", &cert, &key)],
        }),
    )
    .expect("seed");
    (state, cert, key)
}

#[test]
fn tls_patch_default_pair_alone_keeps_sni_map_and_policy() {
    let (mut state, _, _) = seeded_state();
    let before = state.tls_resolver.default_cert_for_test();
    let (cert2, key2) = self_signed_pem();
    patch(
        &mut state,
        serde_json::json!({ "certPem": cert2, "keyPem": key2 }),
    )
    .expect("pair-only patch");
    assert_eq!(sni_names(&state), ["a.example", "b.example"]);
    assert_eq!(
        tls_snapshot_from_state(&state).unwrap().unknown_sni_policy,
        "default"
    );
    assert!(!Arc::ptr_eq(
        &before,
        &state.tls_resolver.default_cert_for_test()
    ));
}

#[test]
fn tls_patch_policy_alone_keeps_default_cert_and_sni_map() {
    let (mut state, _, _) = seeded_state();
    let before = state.tls_resolver.default_cert_for_test();
    patch(
        &mut state,
        serde_json::json!({ "unknownSniPolicy": "reject" }),
    )
    .expect("policy");
    assert_eq!(
        tls_snapshot_from_state(&state).unwrap().unknown_sni_policy,
        "reject"
    );
    assert_eq!(sni_names(&state), ["a.example", "b.example"]);
    assert!(Arc::ptr_eq(
        &before,
        &state.tls_resolver.default_cert_for_test()
    ));
}

#[test]
fn tls_patch_sni_replaces_the_map_and_empty_sni_clears_it() {
    let (mut state, cert, key) = seeded_state();
    patch(
        &mut state,
        serde_json::json!({ "sni": [entry_json("c.example", &cert, &key)] }),
    )
    .expect("replace");
    assert_eq!(sni_names(&state), ["c.example"]);
    assert_eq!(
        tls_snapshot_from_state(&state).unwrap().unknown_sni_policy,
        "default"
    );
    patch(&mut state, serde_json::json!({ "sni": [] })).expect("clear");
    assert!(sni_names(&state).is_empty());
}

#[test]
fn tls_patch_empty_object_changes_nothing() {
    let (mut state, _, _) = seeded_state();
    let before = state.tls_resolver.default_cert_for_test();
    patch(&mut state, serde_json::json!({})).expect("empty patch");
    assert_eq!(
        tls_snapshot_from_state(&state).unwrap().unknown_sni_policy,
        "default"
    );
    assert_eq!(sni_names(&state), ["a.example", "b.example"]);
    assert!(Arc::ptr_eq(
        &before,
        &state.tls_resolver.default_cert_for_test()
    ));
}

#[test]
fn tls_patch_applies_removals_and_upserts_together() {
    let (mut state, cert, key) = seeded_state();
    patch(
        &mut state,
        serde_json::json!({
            "sniRemove": ["A.example"],
            "sniUpsert": [entry_json("c.example", &cert, &key)],
        }),
    )
    .expect("remove + upsert");
    assert_eq!(sni_names(&state), ["b.example", "c.example"]);
    // Removal is checked against the map after a whole-map replacement.
    patch(
        &mut state,
        serde_json::json!({
            "sni": [entry_json("x.example", &cert, &key)],
            "sniRemove": ["x.example"],
            "sniUpsert": [entry_json("y.example", &cert, &key)],
        }),
    )
    .expect("replace, remove, upsert");
    assert_eq!(sni_names(&state), ["y.example"]);
}

#[test]
fn tls_patch_unknown_removal_is_refused_and_applies_nothing() {
    let (mut state, cert, key) = seeded_state();
    let (cert2, key2) = self_signed_pem();
    let before = state.tls_resolver.default_cert_for_test();
    let err = patch(
        &mut state,
        serde_json::json!({
            "certPem": cert2, "keyPem": key2,
            "unknownSniPolicy": "reject",
            "sniUpsert": [entry_json("c.example", &cert, &key)],
            "sniRemove": ["a.example", "missing.example"],
        }),
    )
    .unwrap_err();
    assert!(
        err.to_string().starts_with(
            "E_INVALID_ARGUMENT: tls rotation failed: unknown serverName entry: missing.example"
        ),
        "{}",
        err.to_string()
    );
    assert_eq!(sni_names(&state), ["a.example", "b.example"]);
    assert_eq!(
        tls_snapshot_from_state(&state).unwrap().unknown_sni_policy,
        "default"
    );
    assert!(Arc::ptr_eq(
        &before,
        &state.tls_resolver.default_cert_for_test()
    ));
    // A name only present in the pre-replacement map is unknown.
    let err = patch(
        &mut state,
        serde_json::json!({ "sni": [], "sniRemove": ["a.example"] }),
    )
    .unwrap_err();
    assert!(err.to_string().starts_with(
        "E_INVALID_ARGUMENT: tls rotation failed: unknown serverName entry: a.example"
    ));
    assert_eq!(sni_names(&state), ["a.example", "b.example"]);
}

#[test]
fn tls_patch_cap_applies_to_the_resulting_map() {
    use crate::server_tls::MAX_SNI_ENTRIES;
    let (cert, key) = self_signed_pem();
    let mut state = open_state(true);
    let full: Vec<_> = (0..MAX_SNI_ENTRIES)
        .map(|i| entry_json(&format!("host{i}.example"), &cert, &key))
        .collect();
    patch(&mut state, serde_json::json!({ "sni": full })).expect("fill to the cap");
    let mut expected = sni_names(&state);
    assert_eq!(expected.len(), 1024);
    let limit = "E_LIMIT_EXCEEDED: tls rotation failed:";
    let err = patch(
        &mut state,
        serde_json::json!({ "sniUpsert": [entry_json("over.example", &cert, &key)] }),
    )
    .unwrap_err();
    assert!(err.to_string().starts_with(limit), "{}", err.to_string());
    assert_eq!(sni_names(&state), expected);
    // Replacing an existing name, or removing one while adding one, fits.
    patch(
        &mut state,
        serde_json::json!({ "sniUpsert": [entry_json("HOST0.example", &cert, &key)] }),
    )
    .expect("replace existing at the cap");
    patch(
        &mut state,
        serde_json::json!({
            "sniRemove": ["host1.example"],
            "sniUpsert": [entry_json("over.example", &cert, &key)],
        }),
    )
    .expect("swap at the cap");
    expected.retain(|name| name != "host1.example");
    expected.push("over.example".to_owned());
    assert_eq!(sni_names(&state), expected);
    // A replacement map over the cap is refused too.
    let over: Vec<_> = (0..MAX_SNI_ENTRIES + 1)
        .map(|i| entry_json(&format!("n{i}.example"), &cert, &key))
        .collect();
    let err = patch(&mut state, serde_json::json!({ "sni": over })).unwrap_err();
    assert!(err.to_string().starts_with(limit), "{}", err.to_string());
    assert_eq!(sni_names(&state), expected);
}

#[test]
fn tls_patch_refuses_a_half_pair_and_bad_material_without_changes() {
    let (mut state, cert, key) = seeded_state();
    let before = state.tls_resolver.default_cert_for_test();
    for (case, value) in [
        ("certificate only", serde_json::json!({ "certPem": cert })),
        ("key only", serde_json::json!({ "keyPem": key })),
        (
            "empty key",
            serde_json::json!({ "certPem": cert, "keyPem": "" }),
        ),
        (
            "empty certificate",
            serde_json::json!({ "certPem": "", "keyPem": key }),
        ),
    ] {
        let err = patch(&mut state, value).unwrap_err();
        assert!(
            err.to_string()
                .starts_with("E_INVALID_ARGUMENT: tls rotation failed:"),
            "{case}: expected E_INVALID_ARGUMENT during TLS rotation"
        );
    }
    let (cert2, key2) = self_signed_pem();
    for (case, value) in [
        (
            "empty pair",
            serde_json::json!({ "certPem": "", "keyPem": "" }),
        ),
        (
            "invalid pair",
            serde_json::json!({ "certPem": "nope", "keyPem": "nope" }),
        ),
        (
            "invalid replacement certificate",
            serde_json::json!({
                "certPem": cert2, "keyPem": key2, "unknownSniPolicy": "reject",
                "sni": [entry_json("z.example", "nope", "nope")],
            }),
        ),
        (
            "invalid upsert certificate",
            serde_json::json!({
                "certPem": cert2, "keyPem": key2,
                "sniUpsert": [entry_json("z.example", "nope", "nope")],
            }),
        ),
    ] {
        let err = patch(&mut state, value).unwrap_err();
        assert!(
            err.to_string().starts_with("E_TLS: tls rotation failed:"),
            "{case}: expected E_TLS during TLS rotation"
        );
    }
    assert_eq!(sni_names(&state), ["a.example", "b.example"]);
    assert_eq!(
        tls_snapshot_from_state(&state).unwrap().unknown_sni_policy,
        "default"
    );
    assert!(Arc::ptr_eq(
        &before,
        &state.tls_resolver.default_cert_for_test()
    ));
}

#[test]
fn tls_patch_without_explicit_default_needs_the_pair_to_touch_sni() {
    let (cert, key) = self_signed_pem();
    for (case, value) in [
        ("replace without default", serde_json::json!({ "sni": [] })),
        (
            "policy without default",
            serde_json::json!({ "unknownSniPolicy": "default" }),
        ),
        (
            "upsert without default",
            serde_json::json!({ "sniUpsert": [entry_json("a.example", &cert, &key)] }),
        ),
        (
            "remove without default",
            serde_json::json!({ "sniRemove": [] }),
        ),
    ] {
        let mut state = open_state(false);
        let err = patch(&mut state, value).unwrap_err();
        assert!(
            err.to_string()
                .starts_with("E_INVALID_ARGUMENT: tls rotation failed: SNI management requires"),
            "{case}: expected E_INVALID_ARGUMENT for SNI management during TLS rotation"
        );
        assert!(!state.explicit_default_cert);
    }
    let mut state = open_state(false);
    patch(
        &mut state,
        serde_json::json!({
            "certPem": cert, "keyPem": key,
            "sniUpsert": [entry_json("a.example", &cert, &key)],
        }),
    )
    .expect("pair makes the default explicit");
    assert!(state.explicit_default_cert);
    assert_eq!(sni_names(&state), ["a.example"]);
    // The pair alone is allowed without an explicit default, and makes it so.
    let mut state = open_state(false);
    patch(
        &mut state,
        serde_json::json!({ "certPem": cert, "keyPem": key }),
    )
    .expect("pair");
    assert!(state.explicit_default_cert);
}

#[test]
fn tls_patch_rejects_malformed_fields_and_closed_server() {
    let (mut state, _, _) = seeded_state();
    for (case, value) in [
        ("sni string", serde_json::json!({ "sni": "nope" })),
        (
            "removal string",
            serde_json::json!({ "sniRemove": "a.example" }),
        ),
        ("numeric removal", serde_json::json!({ "sniRemove": [1] })),
        (
            "wildcard removal",
            serde_json::json!({ "sniRemove": ["*"] }),
        ),
        (
            "unknown policy",
            serde_json::json!({ "unknownSniPolicy": "allow" }),
        ),
    ] {
        let err = patch(&mut state, value).unwrap_err();
        assert!(
            err.to_string()
                .starts_with("E_INVALID_ARGUMENT: tls rotation failed:"),
            "{case}: expected E_INVALID_ARGUMENT during TLS rotation"
        );
    }
    assert_eq!(sni_names(&state), ["a.example", "b.example"]);
    state.shutdown_tx = None;
    assert!(
        patch(&mut state, serde_json::json!({}))
            .unwrap_err()
            .to_string()
            .starts_with("E_SESSION_CLOSED")
    );
}

#[tokio::test]
async fn handshake_deadline_bound_succeeds_before_expiry() {
    let deadline = HandshakeDeadline::start(500);
    let val = deadline.bound(async { 42u32 }).await.expect("in budget");
    assert_eq!(val, 42);
    assert!(deadline.elapsed() < Duration::from_secs(5));
}

#[tokio::test(start_paused = true)]
async fn after_an_abort_close_returns_at_the_first_idle_poll_without_the_socket_wait_safety() {
    use crate::spawn_tracked::{TaskKind, server_task_count, spawn_tracked};
    let server_id = u64::MAX - 43001;
    let metrics = Arc::new(ServerMetrics::default());
    let held = hold_socket(&metrics);
    spawn_tracked(
        Arc::clone(&metrics),
        server_id,
        TaskKind::Session,
        crate::panic_guard::PanicScope::Server(server_id),
        std::future::pending::<()>(),
    );
    assert_eq!(server_task_count(server_id), 1);
    let started = tokio::time::Instant::now();
    let poll_interval = Duration::from_millis(1);
    let result = wait_for_server_drain(
        &metrics,
        server_id,
        CloseDrainTiming {
            grace_period: Duration::ZERO,
            abort_period: Duration::from_secs(5),
            poll_interval,
            socket_release: Duration::from_secs(1),
        },
        &None,
    )
    .await;
    assert_eq!(result, None);
    assert_eq!(started.elapsed(), poll_interval);
    assert_eq!(server_task_count(server_id), 0);
    assert_eq!(metrics.session_tasks_active.load(Ordering::Relaxed), 0);
    drop(held);
}
