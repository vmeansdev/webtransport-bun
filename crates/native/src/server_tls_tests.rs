use super::{
    build_default_dev_resolver, build_live_resolver_from_config, build_server_tls_config,
    normalize_server_name, parse_certified_key, parse_private_key, parse_resolver_config,
    wildcard_lookup_key, LiveServerCertResolver, ResolverConfig, SniCertConfig, SniName,
    UnknownSniPolicy,
};
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::CertificateDer;
use std::collections::HashMap;
use std::sync::Arc;

const EC_CERT_PEM: &str = include_str!("../tests/fixtures/tls/ec-cert.pem");
const EC_SEC1_KEY_PEM: &str = include_str!("../tests/fixtures/tls/ec-sec1.pem");
const EC_PKCS8_KEY_PEM: &str = include_str!("../tests/fixtures/tls/ec-pkcs8.pem");
const EC_OTHER_SEC1_KEY_PEM: &str = include_str!("../tests/fixtures/tls/ec-other-sec1.pem");
const RSA_CERT_PEM: &str = include_str!("../tests/fixtures/tls/rsa-cert.pem");
const RSA_KEY_PEM: &str = include_str!("../tests/fixtures/tls/rsa-key.pem");
const RSA_PKCS1_KEY_PEM: &str = include_str!("../tests/fixtures/tls/rsa-key-pkcs1.pem");

#[test]
fn parse_certified_key_accepts_sec1_ecdsa_key() {
    assert!(EC_SEC1_KEY_PEM.starts_with("-----BEGIN EC PRIVATE KEY-----"));
    parse_certified_key(EC_CERT_PEM, EC_SEC1_KEY_PEM).expect("SEC1 ECDSA identity");
}

#[test]
fn parse_certified_key_accepts_pkcs8_ecdsa_key() {
    assert!(EC_PKCS8_KEY_PEM.starts_with("-----BEGIN PRIVATE KEY-----"));
    parse_certified_key(EC_CERT_PEM, EC_PKCS8_KEY_PEM).expect("PKCS#8 ECDSA identity");
}

#[test]
fn parse_certified_key_accepts_rsa_key() {
    parse_certified_key(RSA_CERT_PEM, RSA_KEY_PEM).expect("RSA identity");
}

#[test]
fn parse_certified_key_accepts_pkcs1_rsa_key() {
    assert!(RSA_PKCS1_KEY_PEM.starts_with("-----BEGIN RSA PRIVATE KEY-----"));
    parse_certified_key(RSA_CERT_PEM, RSA_PKCS1_KEY_PEM).expect("PKCS#1 RSA identity");
}

#[test]
fn parse_certified_key_rejects_mismatched_cert_and_key() {
    let err = parse_certified_key(EC_CERT_PEM, EC_OTHER_SEC1_KEY_PEM)
        .expect_err("expected cert/key mismatch");
    assert!(
        err.starts_with("failed to build certified key:"),
        "unexpected certified-key error"
    );
    for line in EC_OTHER_SEC1_KEY_PEM
        .lines()
        .filter(|line| !line.is_empty())
    {
        assert!(!err.contains(line), "error disclosed a private key line");
        if !line.starts_with("-----") {
            assert!(
                !line
                    .as_bytes()
                    .windows(12)
                    .any(|fragment| err.as_bytes().windows(12).any(|window| window == fragment)),
                "error disclosed a private key fragment"
            );
        }
    }
}

#[test]
fn parse_certified_key_rejects_malformed_key_material() {
    let malformed = "-----BEGIN EC PRIVATE KEY-----\nbm90IGEga2V5\n-----END EC PRIVATE KEY-----\n";
    let err =
        parse_certified_key(EC_CERT_PEM, malformed).expect_err("expected malformed key error");
    assert!(!err.contains("bm90IGEga2V5"), "error leaked key bytes");
    assert!(!err.contains("not a key"), "error leaked decoded key bytes");
    assert!(
        err.starts_with("failed to build certified key:"),
        "malformed DER must fail during certified key construction"
    );
}

#[test]
fn parse_certified_key_rejects_certificate_used_as_key() {
    let err = parse_certified_key(EC_CERT_PEM, EC_CERT_PEM).expect_err("expected key error");
    assert_eq!(err, "private key PEM contained no private key");
}

#[test]
fn parse_certified_key_rejects_missing_certificates() {
    let err = parse_certified_key("", EC_SEC1_KEY_PEM).expect_err("expected parse error");
    assert!(err.contains("certificate PEM contained no certificates"));
}

#[test]
fn parse_private_key_rejects_missing_key_material() {
    let err = parse_private_key("").expect_err("expected missing private key");
    assert_eq!(err, "private key PEM contained no private key");
}

#[test]
fn default_dev_resolver_produces_cert() {
    let resolver = build_default_dev_resolver().expect("resolver");
    let tls_config = build_server_tls_config(resolver).expect("tls config");
    assert_eq!(tls_config.alpn_protocols, vec![b"h3".to_vec()]);
    assert!(served_leaf(&tls_config, "localhost").is_some());
}

#[test]
fn parse_resolver_config_rejects_duplicate_server_name() {
    let identity = wtransport::Identity::self_signed(["localhost"]).expect("identity");
    let cert_pem = identity
        .certificate_chain()
        .as_slice()
        .iter()
        .map(wtransport::tls::Certificate::to_pem)
        .collect::<Vec<_>>()
        .join("");
    let key_pem = identity.private_key().to_secret_pem();
    let err = parse_resolver_config(&ResolverConfig {
        default_cert_pem: cert_pem.clone(),
        default_key_pem: key_pem.clone(),
        sni_certs: vec![
            SniCertConfig {
                server_name: "foo.test".into(),
                cert_pem: cert_pem.clone(),
                key_pem: key_pem.clone(),
            },
            SniCertConfig {
                server_name: "FOO.test".into(),
                cert_pem,
                key_pem,
            },
        ],
        unknown_sni_policy: UnknownSniPolicy::Reject,
    })
    .expect_err("expected duplicate serverName error");
    assert_eq!(err.code, "E_INVALID_ARGUMENT");
    assert_eq!(
        err.detail,
        r#"duplicate serverName entry after normalization: "FOO.test" conflicts with "foo.test" as "foo.test""#
    );
}

#[test]
fn tls_snapshot_lists_sorted_names_and_policy() {
    let identity = wtransport::Identity::self_signed(["localhost"]).expect("identity");
    let cert_pem = identity
        .certificate_chain()
        .as_slice()
        .iter()
        .map(wtransport::tls::Certificate::to_pem)
        .collect::<Vec<_>>()
        .join("");
    let key_pem = identity.private_key().to_secret_pem();
    let default_cert = parse_certified_key(&cert_pem, &key_pem).expect("default cert");
    let mut certs_by_name = HashMap::new();
    certs_by_name.insert(sni("z.example"), Arc::clone(&default_cert));
    certs_by_name.insert(sni("a.example"), Arc::clone(&default_cert));
    let resolver =
        LiveServerCertResolver::new(default_cert, certs_by_name, UnknownSniPolicy::Default);
    let snapshot = resolver.tls_snapshot().expect("tls snapshot");
    assert_eq!(
        snapshot.sni_server_names,
        vec!["a.example".to_string(), "z.example".to_string()]
    );
    assert_eq!(snapshot.unknown_sni_policy, UnknownSniPolicy::Default);
}

fn sni(name: &str) -> SniName {
    normalize_server_name(name).expect("valid server name")
}

fn normalized(name: &str) -> Result<String, String> {
    normalize_server_name(name).map(|name| name.as_str().to_owned())
}

#[test]
fn normalize_server_name_accepts_valid_wildcard() {
    assert_eq!(
        normalized("*.Example.COM.").expect("normalized wildcard"),
        "*.example.com"
    );
    assert_eq!(
        normalized("*.bücher.example").expect("normalized wildcard idna"),
        "*.xn--bcher-kva.example"
    );
}

#[test]
fn normalize_server_name_applies_idna_to_unicode_hostnames() {
    assert_eq!(
        normalized("BÜCHER.example").expect("normalized exact idna"),
        "xn--bcher-kva.example"
    );
}

#[test]
fn normalize_server_name_rejects_invalid_wildcard_shapes() {
    for server_name in ["*", "*example.com", "api.*.example.com", "*.com"] {
        let err = normalize_server_name(server_name).expect_err("expected wildcard error");
        assert!(err.contains("wildcard serverName"));
    }
}

#[test]
fn wildcard_lookup_key_is_single_label_only() {
    assert_eq!(
        wildcard_lookup_key("api.example.com")
            .as_ref()
            .map(SniName::as_str),
        Some("*.example.com")
    );
    assert_eq!(
        wildcard_lookup_key("api.dev.example.com")
            .as_ref()
            .map(SniName::as_str),
        Some("*.dev.example.com")
    );
    assert_eq!(wildcard_lookup_key("example.com"), None);
    assert_eq!(wildcard_lookup_key("localhost"), None);
}

const SNI_RULES: &str = include_str!("../../conformance/sni-server-names.json");

fn identity_pems(name: &str) -> (String, String) {
    let identity = wtransport::Identity::self_signed([name]).expect("identity");
    let cert_pem = identity
        .certificate_chain()
        .as_slice()
        .iter()
        .map(wtransport::tls::Certificate::to_pem)
        .collect::<Vec<_>>()
        .join("");
    (cert_pem, identity.private_key().to_secret_pem())
}

fn rules() -> serde_json::Value {
    serde_json::from_str(SNI_RULES).expect("sni rules fixture")
}

fn strings(value: &serde_json::Value) -> Vec<String> {
    value
        .as_array()
        .expect("array")
        .iter()
        .map(|v| v.as_str().expect("string").to_string())
        .collect()
}

fn config_for(names: &[String], policy: UnknownSniPolicy) -> (ResolverConfig, Vec<String>, String) {
    let (default_cert, default_key) = identity_pems("default.test");
    let mut sni_certs = Vec::new();
    let mut leaf_pems = Vec::new();
    for name in names {
        let (cert_pem, key_pem) = identity_pems("entry.test");
        leaf_pems.push(cert_pem.clone());
        sni_certs.push(SniCertConfig {
            server_name: name.clone(),
            cert_pem,
            key_pem,
        });
    }
    (
        ResolverConfig {
            default_cert_pem: default_cert.clone(),
            default_key_pem: default_key,
            sni_certs,
            unknown_sni_policy: policy,
        },
        leaf_pems,
        default_cert,
    )
}

#[test]
fn sni_rules_normalize_rows_match_the_shared_fixture() {
    for row in rules()["normalize"].as_array().expect("rows") {
        let input = row["input"].as_str().expect("input");
        let got = normalized(input);
        match (row.get("normalized"), row.get("refusal")) {
            (Some(want), None) => {
                assert_eq!(got, Ok(want.as_str().unwrap().to_string()), "{input:?}")
            }
            (None, Some(want)) => {
                assert_eq!(got, Err(want.as_str().unwrap().to_string()), "{input:?}")
            }
            _ => panic!("row needs exactly one of normalized/refusal: {row}"),
        }
    }
}

#[test]
fn sni_rules_batches_match_the_shared_fixture() {
    for row in rules()["batches"].as_array().expect("batches") {
        let names = strings(&row["names"]);
        let (config, _, _) = config_for(&names, UnknownSniPolicy::Reject);
        let got = parse_resolver_config(&config);
        match (row.get("normalized"), row.get("refusal")) {
            (Some(want), None) => {
                let (_, certs, _) = got.unwrap_or_else(|e| panic!("{names:?}: {e}"));
                let mut keys = certs
                    .keys()
                    .map(|name| name.as_str().to_owned())
                    .collect::<Vec<_>>();
                keys.sort();
                assert_eq!(keys, strings(want), "{names:?}");
            }
            (None, Some(want)) => {
                let err = got
                    .err()
                    .unwrap_or_else(|| panic!("{names:?} should be refused"));
                assert_eq!(err.code, "E_INVALID_ARGUMENT", "{names:?}");
                assert_eq!(err.detail, want.as_str().unwrap(), "{names:?}");
            }
            _ => panic!("row needs exactly one of normalized/refusal: {row}"),
        }
    }
}

#[test]
fn sni_rules_removals_match_the_shared_fixture() {
    // Independent canonical names from SPEC.md. Snapshot contents and the
    // normalizer under test must never supply the expected state.
    let fixture = rules();
    let rows = fixture["removals"].as_array().expect("removals");
    let cases: [(&str, &[&str], &[&str]); 6] = [
        (
            "BÜCHER.example.",
            &["other.example", "xn--bcher-kva.example"],
            &["other.example"],
        ),
        ("xn--bcher-kva.example", &["xn--bcher-kva.example"], &[]),
        ("*.EXAMPLE.com", &["*.example.com"], &[]),
        ("b.example", &["a.example"], &["a.example"]),
        ("bad name", &["a.example"], &["a.example"]),
        ("", &["a.example"], &["a.example"]),
    ];
    assert_eq!(rows.len(), cases.len());
    for (row, (probe, before, after)) in rows.iter().zip(cases) {
        let names = strings(&row["configured"]);
        let remove = row["remove"].as_str().expect("remove");
        let (config, _, _) = config_for(&names, UnknownSniPolicy::Reject);
        let resolver = build_live_resolver_from_config(&config).expect("resolver");
        assert_eq!(remove, probe);
        assert_eq!(
            resolver
                .tls_snapshot()
                .expect("before removal")
                .sni_server_names,
            before,
            "canonical entries before removal of {remove:?}"
        );
        let got = normalize_server_name(remove).and_then(|name| resolver.remove_sni_cert(&name));
        match (row.get("removed"), row.get("refusal")) {
            (Some(want), None) => {
                let removed = want.as_bool().unwrap();
                assert_eq!(got, Ok(removed), "{remove:?}");
                assert_eq!(removed, before.len() != after.len());
            }
            (None, Some(want)) => {
                assert_eq!(got, Err(want.as_str().unwrap().to_string()), "{remove:?}")
            }
            _ => panic!("row needs exactly one of removed/refusal: {row}"),
        }
        assert_eq!(
            resolver
                .tls_snapshot()
                .expect("after removal")
                .sni_server_names,
            after,
            "remaining names after removing {remove:?}"
        );
    }
}

#[derive(Debug)]
struct AcceptAnyCert;

impl rustls::client::danger::ServerCertVerifier for AcceptAnyCert {
    fn verify_server_cert(
        &self,
        _: &CertificateDer<'_>,
        _: &[CertificateDer<'_>],
        _: &rustls::pki_types::ServerName<'_>,
        _: &[u8],
        _: rustls::pki_types::UnixTime,
    ) -> Result<rustls::client::danger::ServerCertVerified, rustls::Error> {
        Ok(rustls::client::danger::ServerCertVerified::assertion())
    }
    fn verify_tls12_signature(
        &self,
        _: &[u8],
        _: &CertificateDer<'_>,
        _: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        Ok(rustls::client::danger::HandshakeSignatureValid::assertion())
    }
    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        signature: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(
            message,
            cert,
            signature,
            &rustls::crypto::ring::default_provider().signature_verification_algorithms,
        )
    }
    fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
        rustls::crypto::ring::default_provider()
            .signature_verification_algorithms
            .supported_schemes()
    }
}

/// Runs an in-memory TLS 1.3 handshake as a client sending `hello` and
/// returns the leaf DER the server presented, or `None` when it refused.
fn served_leaf(config: &rustls::ServerConfig, hello: &str) -> Option<Vec<u8>> {
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let mut client_config = rustls::ClientConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13])
        .expect("client versions")
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(AcceptAnyCert))
        .with_no_client_auth();
    client_config.alpn_protocols = vec![b"h3".to_vec()];
    let name = rustls::pki_types::ServerName::try_from(hello.to_string()).expect("hello name");
    let mut client = rustls::ClientConnection::new(Arc::new(client_config), name).expect("client");
    let mut server = rustls::ServerConnection::new(Arc::new(config.clone())).expect("server");
    for _ in 0..16 {
        let mut buf = Vec::new();
        if client.wants_write() {
            assert!(client.write_tls(&mut buf).expect("client write") > 0);
            server.read_tls(&mut buf.as_slice()).expect("server read");
            if let Err(err) = server.process_new_packets() {
                assert!(
                    matches!(&err, rustls::Error::General(reason) if reason == "no server certificate chain resolved"),
                    "unrelated server TLS failure for {hello}: {err:?}"
                );
                return None;
            }
        }
        let mut buf = Vec::new();
        if server.wants_write() {
            assert!(server.write_tls(&mut buf).expect("server write") > 0);
            client.read_tls(&mut buf.as_slice()).expect("client read");
            client.process_new_packets().expect("client TLS processing");
        }
        if !client.is_handshaking() && !server.is_handshaking() {
            assert_eq!(client.alpn_protocol(), Some(b"h3".as_slice()));
            assert_eq!(server.alpn_protocol(), Some(b"h3".as_slice()));
            let leaf = client
                .peer_certificates()
                .and_then(|certs| certs.first())
                .expect("completed handshake must include a leaf");
            return Some(leaf.as_ref().to_vec());
        }
    }
    panic!("TLS handshake did not finish for {hello}");
}

fn leaf_der(pem: &str) -> Vec<u8> {
    CertificateDer::pem_slice_iter(pem.as_bytes())
        .next()
        .expect("cert")
        .expect("cert pem")
        .as_ref()
        .to_vec()
}

#[test]
fn sni_rules_handshakes_match_the_shared_fixture() {
    for row in rules()["handshakes"].as_array().expect("handshakes") {
        let names = strings(&row["configured"]);
        let policy = match row["policy"].as_str().unwrap() {
            "default" => UnknownSniPolicy::Default,
            "reject" => UnknownSniPolicy::Reject,
            other => panic!("bad SNI policy: {other}"),
        };
        let hello = row["hello"].as_str().expect("hello");
        let (config, leaves, default_pem) = config_for(&names, policy);
        let resolver = build_live_resolver_from_config(&config).expect("resolver");
        let tls = build_server_tls_config(Arc::clone(&resolver)).expect("tls config");
        let got = served_leaf(&tls, hello);
        let want = match &row["serves"] {
            serde_json::Value::Number(n) => Some(leaf_der(&leaves[n.as_u64().unwrap() as usize])),
            serde_json::Value::String(s) if s == "default" => Some(leaf_der(&default_pem)),
            serde_json::Value::String(s) if s == "rejected" => None,
            other => panic!("bad serves: {other}"),
        };
        assert_eq!(got, want, "{names:?} hello {hello:?}");
        let metrics = resolver.metrics_snapshot();
        assert_eq!(
            metrics.sni_cert_selections,
            u64::from(row["serves"].is_number()),
            "SNI selection for {hello}"
        );
        assert_eq!(
            metrics.default_cert_selections,
            u64::from(row["serves"] == "default"),
            "default selection for {hello}"
        );
        assert_eq!(
            metrics.unknown_sni_rejected_count,
            u64::from(row["serves"] == "rejected"),
            "unknown SNI rejection for {hello}"
        );
    }
}

/// rustls accepts this as a DNS name and puts it in the ClientHello, but it
/// is a malformed punycode label our rules refuse.
const UNNORMALIZABLE_HELLO: &str = "xn--0.example";

fn unnormalizable_hello_handshake(
    names: &[String],
    policy: UnknownSniPolicy,
) -> (Option<Vec<u8>>, super::ResolverMetricsSnapshot, Vec<u8>) {
    assert!(
        normalize_server_name(UNNORMALIZABLE_HELLO).is_err(),
        "the probe name must not normalize, or this test covers nothing"
    );
    let (config, _, default_pem) = config_for(names, policy);
    let resolver = build_live_resolver_from_config(&config).expect("resolver");
    let tls = build_server_tls_config(Arc::clone(&resolver)).expect("tls config");
    let leaf = served_leaf(&tls, UNNORMALIZABLE_HELLO);
    (leaf, resolver.metrics_snapshot(), leaf_der(&default_pem))
}

#[test]
fn unnormalizable_client_name_gets_the_default_cert_under_the_default_policy() {
    let names = vec!["known.example".to_string()];
    let (leaf, metrics, default_leaf) =
        unnormalizable_hello_handshake(&names, UnknownSniPolicy::Default);
    assert_eq!(leaf, Some(default_leaf));
    assert_eq!(metrics.sni_cert_selections, 0);
    assert_eq!(metrics.default_cert_selections, 1);
    assert_eq!(metrics.unknown_sni_rejected_count, 0);
}

#[test]
fn unnormalizable_client_name_is_rejected_and_counted_under_the_reject_policy() {
    let names = vec!["known.example".to_string()];
    let (leaf, metrics, _) = unnormalizable_hello_handshake(&names, UnknownSniPolicy::Reject);
    assert_eq!(leaf, None);
    assert_eq!(metrics.unknown_sni_rejected_count, 1);
    assert_eq!(metrics.sni_cert_selections, 0);
    assert_eq!(metrics.default_cert_selections, 0);
}

#[test]
fn unnormalizable_client_name_gets_the_default_cert_when_no_sni_entries_exist() {
    let (leaf, metrics, default_leaf) =
        unnormalizable_hello_handshake(&[], UnknownSniPolicy::Reject);
    assert_eq!(leaf, Some(default_leaf));
    assert_eq!(metrics.sni_cert_selections, 0);
    assert_eq!(metrics.default_cert_selections, 1);
    assert_eq!(metrics.unknown_sni_rejected_count, 0);
}

/// Each change under the resolver's lock is a whole-value assignment, so what a
/// panic leaves behind is usable: handshakes and later rotations go on.
#[test]
fn a_poisoned_resolver_still_serves_and_rotates() {
    let (config, _, _) = config_for(&["a.example".to_string()], UnknownSniPolicy::Reject);
    let resolver = build_live_resolver_from_config(&config).expect("resolver");
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _guard = resolver.inner.write();
        panic!("poison probe");
    }));
    assert!(resolver.inner.is_poisoned());
    let names = |expected: &[&str]| {
        let snapshot = resolver.tls_snapshot().expect("snapshot");
        assert_eq!(snapshot.sni_server_names, expected);
    };
    names(&["a.example"]);
    assert_eq!(resolver.remove_sni_cert(&sni("a.example")), Ok(true));
    names(&[]);
    let replacement = resolver.default_cert_for_test();
    resolver.replace_default(replacement).expect("rotate");
}
