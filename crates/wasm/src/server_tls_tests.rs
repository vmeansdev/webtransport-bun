use super::*;

fn independent_leaf_digest(der: &[u8]) -> String {
    use base64::Engine as _;
    use sha2::{Digest, Sha256};
    base64::engine::general_purpose::STANDARD.encode(Sha256::digest(der))
}

fn generated_certified_key(common_name: &str) -> Arc<CertifiedKey> {
    let generated = crate::cert::generate(common_name, 14, 1_700_000_000).expect("cert");
    certified_key_from_der(generated.cert_der, generated.key_der).expect("certified key")
}

#[test]
fn unknown_sni_policy_parses_and_rejects_unknown_values() {
    assert_eq!(
        UnknownSniPolicy::parse(None).unwrap(),
        UnknownSniPolicy::Reject
    );
    assert_eq!(
        UnknownSniPolicy::parse(Some("reject")).unwrap(),
        UnknownSniPolicy::Reject
    );
    assert_eq!(
        UnknownSniPolicy::parse(Some("default")).unwrap(),
        UnknownSniPolicy::Default
    );
    let err = UnknownSniPolicy::parse(Some("bogus")).unwrap_err();
    assert!(err.starts_with("E_INVALID_ARGUMENT:"), "{err}");
    assert!(err.contains("bogus"));
}

#[test]
fn resolver_serves_default_when_no_sni_configured() {
    let default = generated_certified_key("default.test");
    let (tls, resolver) = server_config_with_live_resolver_key(Arc::clone(&default)).unwrap();
    let snapshot: serde_json::Value = serde_json::from_str(&resolver.snapshot_json()).unwrap();
    assert_eq!(snapshot["defaultCertPresent"], true);
    assert_eq!(
        snapshot["defaultCertHashBase64"],
        independent_leaf_digest(default.cert[0].as_ref())
    );
    assert_eq!(
        served_leaf(&tls, &resolver, "unmapped.test"),
        Some(default.cert[0].as_ref().to_vec())
    );
    assert_eq!(snapshot["sniServerNames"], serde_json::json!([]));
    assert_eq!(snapshot["unknownSniPolicy"], "reject");
}

#[test]
fn resolver_selects_sni_entry_by_exact_name_case_insensitively() {
    let default = generated_certified_key("default.test");
    let sni_key = generated_certified_key("sni.test");
    let (tls, resolver) = server_config_with_live_resolver_key(Arc::clone(&default)).unwrap();
    resolver.set_sni(vec![(
        SniName::parse("sni.test").unwrap(),
        Arc::clone(&sni_key),
    )]);
    let snapshot: serde_json::Value = serde_json::from_str(&resolver.snapshot_json()).unwrap();
    assert_eq!(snapshot["sniServerNames"], serde_json::json!(["sni.test"]));
    assert_eq!(
        served_leaf(&tls, &resolver, "SnI.TeSt"),
        Some(sni_key.cert[0].as_ref().to_vec())
    );
}

#[test]
fn unknown_sni_reject_policy_rejects_and_default_policy_falls_back() {
    let default = generated_certified_key("default.test");
    let default_hash = default_cert_hash(Some(&default));
    let sni_key = generated_certified_key("known.test");
    let (tls, resolver) = server_config_with_live_resolver_key(Arc::clone(&default)).unwrap();
    resolver.set_sni(vec![(SniName::parse("known.test").unwrap(), sni_key)]);
    assert_eq!(resolver.default_cert_hash_base64(), default_hash);

    assert_eq!(served_leaf(&tls, &resolver, "other.test"), None);
    resolver.set_unknown_policy(UnknownSniPolicy::Default);
    assert_eq!(
        served_leaf(&tls, &resolver, "other.test"),
        Some(default.cert[0].as_ref().to_vec())
    );
    let snapshot: serde_json::Value = serde_json::from_str(&resolver.snapshot_json()).unwrap();
    assert_eq!(snapshot["unknownSniPolicy"], "default");
}

#[test]
fn upsert_and_remove_edit_the_sni_map_in_place() {
    let (tls, resolver) =
        server_config_with_live_resolver_key(generated_certified_key("default.test")).unwrap();
    let first = generated_certified_key("one.test");
    let second = generated_certified_key("two.test");
    let name = |raw: &str| SniName::parse(raw).unwrap();
    resolver.upsert_sni(name("one.test"), Arc::clone(&first));
    resolver.upsert_sni(name("two.test"), second);
    assert_eq!(resolver.sni_names(), vec!["one.test", "two.test"]);

    assert_eq!(
        served_leaf(&tls, &resolver, "one.test"),
        Some(first.cert[0].as_ref().to_vec())
    );
    // Replacing an existing name does not duplicate it.
    let replacement = generated_certified_key("one.test");
    assert_eq!(name("ONE.TEST"), "one.test");
    resolver.upsert_sni(name("ONE.TEST"), Arc::clone(&replacement));
    assert_eq!(resolver.sni_names(), vec!["one.test", "two.test"]);

    assert_eq!(
        served_leaf(&tls, &resolver, "one.test"),
        Some(replacement.cert[0].as_ref().to_vec())
    );
    assert!(resolver.remove_sni(&name("One.Test")));
    assert_eq!(served_leaf(&tls, &resolver, "one.test"), None);
    assert!(!resolver.remove_sni(&name("One.Test")));
    assert_eq!(resolver.sni_names(), vec!["two.test"]);

    // Whole-map replacement still works alongside the incremental ops.
    resolver.set_sni(vec![(name("three.test"), first)]);
    assert_eq!(resolver.sni_names(), vec!["three.test"]);
}

#[test]
fn replace_default_rotates_and_changes_the_exported_hash() {
    let first = generated_certified_key("first.test");
    let first_hash = Some(independent_leaf_digest(first.cert[0].as_ref()));
    let resolver = LiveServerCertResolver::new(Some(first), UnknownSniPolicy::Reject);
    assert_eq!(resolver.default_cert_hash_base64(), first_hash);

    let second = generated_certified_key("second.test");
    let second_hash = Some(independent_leaf_digest(second.cert[0].as_ref()));
    assert_ne!(first_hash, second_hash);
    resolver.replace_default(second);
    assert_eq!(resolver.default_cert_hash_base64(), second_hash);
}

#[test]
fn default_cert_hash_is_none_without_a_default_cert() {
    assert_eq!(default_cert_hash(None), None);
    let resolver = LiveServerCertResolver::new(None, UnknownSniPolicy::Reject);
    assert_eq!(resolver.default_cert_hash_base64(), None);
    let snapshot: serde_json::Value = serde_json::from_str(&resolver.snapshot_json()).unwrap();
    assert_eq!(snapshot["defaultCertPresent"], false);
    assert_eq!(
        snapshot.get("defaultCertHashBase64"),
        Some(&serde_json::Value::Null)
    );
}

#[test]
fn certified_key_from_pem_rejects_missing_cert_and_key() {
    let err = certified_key_from_pem("", "").unwrap_err();
    assert_eq!(err, "E_TLS: no certificates in certPem");

    let generated = crate::cert::generate("pem.test", 14, 1_700_000_000).expect("cert");
    let err = certified_key_from_pem(&generated.cert_pem, "").unwrap_err();
    assert_eq!(err, "E_TLS: no private key in keyPem");

    let key =
        certified_key_from_pem(&generated.cert_pem, &generated.key_pem).expect("parsed pem key");
    assert_eq!(key.cert.len(), 1);
    assert_eq!(key.cert[0].as_ref(), generated.cert_der);
}

#[test]
fn server_config_with_live_resolver_sets_h3_alpn_and_returns_matching_resolver() {
    let generated = crate::cert::generate("cfg.test", 14, 1_700_000_000).expect("cert");
    let expected_hash = independent_leaf_digest(&generated.cert_der);
    let (cfg, resolver) = server_config_with_live_resolver(generated.cert_der, generated.key_der)
        .expect("server config");
    assert_eq!(cfg.alpn_protocols, vec![b"h3".to_vec()]);
    assert_eq!(resolver.default_cert_hash_base64(), Some(expected_hash));
}

const SNI_RULES: &str = include_str!("../../conformance/sni-server-names.json");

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

#[test]
fn sni_rules_normalize_rows_match_the_shared_fixture() {
    for row in rules()["normalize"].as_array().expect("rows") {
        let input = row["input"].as_str().expect("input");
        let got = normalize_sni_name(input);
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
        let mut batch = SniNameBatch::new();
        let got: Result<Vec<String>, String> = names
            .iter()
            .map(|name| batch.admit(name).map(|n| n.to_string()))
            .collect();
        match (row.get("normalized"), row.get("refusal")) {
            (Some(want), None) => {
                let mut keys = got.unwrap_or_else(|e| panic!("{names:?}: {e}"));
                keys.sort();
                assert_eq!(keys, strings(want), "{names:?}");
            }
            (None, Some(want)) => assert_eq!(
                got,
                Err(format!("E_INVALID_ARGUMENT: {}", want.as_str().unwrap())),
                "{names:?}"
            ),
            _ => panic!("row needs exactly one of normalized/refusal: {row}"),
        }
    }
}

#[test]
fn sni_rules_removals_match_the_shared_fixture() {
    let key = generated_certified_key("entry.test");
    for row in rules()["removals"].as_array().expect("removals") {
        let remove = row["remove"].as_str().expect("remove");
        let resolver = LiveServerCertResolver::new(None, UnknownSniPolicy::Reject);
        let mut batch = SniNameBatch::new();
        let entries = strings(&row["configured"])
            .iter()
            .map(|name| {
                (
                    batch.admit(name).expect("configured name"),
                    Arc::clone(&key),
                )
            })
            .collect();
        resolver.set_sni(entries);
        let got = SniName::parse(remove).map(|name| resolver.remove_sni(&name));
        match (row.get("removed"), row.get("refusal")) {
            (Some(want), None) => assert_eq!(got, Ok(want.as_bool().unwrap()), "{remove:?}"),
            (None, Some(want)) => {
                assert_eq!(got, Err(want.as_str().unwrap().to_string()), "{remove:?}")
            }
            _ => panic!("row needs exactly one of removed/refusal: {row}"),
        }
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
        _: &[u8],
        _: &CertificateDer<'_>,
        _: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        Ok(rustls::client::danger::HandshakeSignatureValid::assertion())
    }
    fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
        rustls::crypto::ring::default_provider()
            .signature_verification_algorithms
            .supported_schemes()
    }
}

/// Runs an in-memory TLS 1.3 handshake as a client sending `hello` and
/// returns the leaf DER the server presented, or `None` when it refused.
fn served_leaf(
    config: &ServerConfig,
    resolver: &LiveServerCertResolver,
    hello: &str,
) -> Option<Vec<u8>> {
    let selections = || {
        let snapshot: serde_json::Value = serde_json::from_str(&resolver.snapshot_json()).unwrap();
        [
            "unknownSniRejectedCount",
            "defaultCertSelections",
            "sniCertSelections",
        ]
        .map(|name| snapshot[name].as_u64().unwrap())
    };
    let [rejected, defaults, matched] = selections();
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let mut client_config = rustls::ClientConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13])
        .expect("client versions")
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(AcceptAnyCert))
        .with_no_client_auth();
    client_config.alpn_protocols = config.alpn_protocols.clone();
    let name = rustls::pki_types::ServerName::try_from(hello.to_string()).expect("hello name");
    let mut client = rustls::ClientConnection::new(Arc::new(client_config), name).expect("client");
    let mut server = rustls::ServerConnection::new(Arc::new(config.clone())).expect("server");
    for _ in 0..16 {
        let mut buf = Vec::new();
        while client.wants_write() {
            client.write_tls(&mut buf).expect("client write");
        }
        if !buf.is_empty() {
            server.read_tls(&mut buf.as_slice()).expect("server read");
            if let Err(error) = server.process_new_packets() {
                assert_eq!(
                    selections(),
                    [rejected + 1, defaults, matched],
                    "TLS failure without exactly one unknown-SNI rejection for {hello}: {error}"
                );
                return None;
            }
        }
        let mut buf = Vec::new();
        while server.wants_write() {
            server.write_tls(&mut buf).expect("server write");
        }
        if !buf.is_empty() {
            client.read_tls(&mut buf.as_slice()).expect("client read");
            client
                .process_new_packets()
                .expect("unexpected client TLS failure");
        }
        if !client.is_handshaking() && !server.is_handshaking() {
            assert_eq!(
                selections()[0],
                rejected,
                "successful TLS counted as a rejection"
            );
            let leaf = client
                .peer_certificates()
                .and_then(|certs| certs.first())
                .expect("successful TLS with no leaf");
            return Some(leaf.as_ref().to_vec());
        }
    }
    panic!("TLS did not complete within 16 rounds for {hello}")
}

#[test]
fn sni_rules_handshakes_match_the_shared_fixture() {
    for row in rules()["handshakes"].as_array().expect("handshakes") {
        let names = strings(&row["configured"]);
        let policy = UnknownSniPolicy::parse(row["policy"].as_str()).expect("policy");
        let hello = row["hello"].as_str().expect("hello");
        let default_key = generated_certified_key("default.test");
        let (tls, resolver) =
            server_config_with_live_resolver_key(Arc::clone(&default_key)).expect("config");
        resolver.set_unknown_policy(policy);
        let mut batch = SniNameBatch::new();
        let mut entry_keys = Vec::new();
        let mut entries = Vec::new();
        for name in &names {
            let key = generated_certified_key("entry.test");
            entry_keys.push(Arc::clone(&key));
            entries.push((batch.admit(name).expect("configured name"), key));
        }
        resolver.set_sni(entries);
        let leaf = |key: &Arc<CertifiedKey>| key.cert[0].as_ref().to_vec();
        let want = match &row["serves"] {
            serde_json::Value::Number(n) => Some(leaf(&entry_keys[n.as_u64().unwrap() as usize])),
            serde_json::Value::String(s) if s == "default" => Some(leaf(&default_key)),
            serde_json::Value::String(s) if s == "rejected" => None,
            other => panic!("bad serves: {other}"),
        };
        assert_eq!(
            served_leaf(&tls, &resolver, hello),
            want,
            "{names:?} hello {hello:?}"
        );
    }
}

/// rustls accepts this as a DNS name and puts it in the ClientHello, but it
/// is a malformed punycode label our rules refuse.
const UNNORMALIZABLE_HELLO: &str = "xn--0.example";

/// Handshakes with `UNNORMALIZABLE_HELLO` against a resolver holding
/// `names`; returns the served leaf, the metrics snapshot and the default leaf.
fn unnormalizable_hello_handshake(
    names: &[&str],
    policy: UnknownSniPolicy,
) -> (Option<Vec<u8>>, serde_json::Value, Vec<u8>) {
    assert!(
        normalize_sni_name(UNNORMALIZABLE_HELLO).is_err(),
        "the probe name must not normalize, or this test covers nothing"
    );
    let default_key = generated_certified_key("default.test");
    let (tls, resolver) =
        server_config_with_live_resolver_key(Arc::clone(&default_key)).expect("config");
    resolver.set_unknown_policy(policy);
    let mut batch = SniNameBatch::new();
    let entries = names
        .iter()
        .map(|name| {
            (
                batch.admit(name).expect("configured name"),
                generated_certified_key("entry.test"),
            )
        })
        .collect();
    resolver.set_sni(entries);
    let leaf = served_leaf(&tls, &resolver, UNNORMALIZABLE_HELLO);
    let snapshot = serde_json::from_str(&resolver.snapshot_json()).expect("snapshot");
    (leaf, snapshot, default_key.cert[0].as_ref().to_vec())
}

#[test]
fn unnormalizable_client_name_gets_the_default_cert_under_the_default_policy() {
    let (leaf, metrics, default_leaf) =
        unnormalizable_hello_handshake(&["known.example"], UnknownSniPolicy::Default);
    assert_eq!(leaf, Some(default_leaf));
    assert_eq!(metrics["defaultCertSelections"], 1);
    assert_eq!(metrics["unknownSniRejectedCount"], 0);
}

#[test]
fn unnormalizable_client_name_is_rejected_and_counted_under_the_reject_policy() {
    let (leaf, metrics, _) =
        unnormalizable_hello_handshake(&["known.example"], UnknownSniPolicy::Reject);
    assert_eq!(leaf, None);
    assert_eq!(metrics["unknownSniRejectedCount"], 1);
    assert_eq!(metrics["defaultCertSelections"], 0);
}

#[test]
fn unnormalizable_client_name_gets_the_default_cert_when_no_sni_entries_exist() {
    let (leaf, metrics, default_leaf) =
        unnormalizable_hello_handshake(&[], UnknownSniPolicy::Reject);
    assert_eq!(leaf, Some(default_leaf));
    assert_eq!(metrics["defaultCertSelections"], 1);
    assert_eq!(metrics["unknownSniRejectedCount"], 0);
}

#[test]
fn wildcard_suffix_requires_two_labels_and_matches_only_one_more() {
    let (tls, resolver) =
        server_config_with_live_resolver_key(generated_certified_key("default.test")).unwrap();
    let wildcard = generated_certified_key("wildcard.test");
    let refusal = SniName::parse("*.test.");
    assert_eq!(
        refusal.map(|name| resolver.upsert_sni(name, Arc::clone(&wildcard))),
        Err("wildcard serverName must include at least two labels after \"*.\"".to_string()),
        "single-label wildcard suffix must be refused"
    );
    assert!(
        resolver.sni_names().is_empty(),
        "invalid wildcard changed the map"
    );
    resolver.upsert_sni(SniName::parse("*.a.test").unwrap(), Arc::clone(&wildcard));
    assert_eq!(
        served_leaf(&tls, &resolver, "b.a.test"),
        Some(wildcard.cert[0].as_ref().to_vec()),
        "single additional label must match"
    );
    assert_eq!(
        served_leaf(&tls, &resolver, "a.test"),
        None,
        "wildcard matched apex"
    );
    assert_eq!(
        served_leaf(&tls, &resolver, "c.b.a.test"),
        None,
        "wildcard matched two labels"
    );
}

#[test]
fn a_poisoned_resolver_still_resolves_counts_and_edits() {
    let default = generated_certified_key("default.test");
    let sni_key = generated_certified_key("sni.test");
    let (tls, resolver) = server_config_with_live_resolver_key(Arc::clone(&default)).unwrap();
    resolver.upsert_sni(SniName::parse("sni.test").unwrap(), Arc::clone(&sni_key));
    let inner = Arc::clone(&resolver.inner);
    let poisoner = std::thread::spawn(move || {
        let _guard = inner.lock().unwrap();
        panic!("poison the resolver lock");
    });
    assert!(poisoner.join().is_err());
    assert!(resolver.inner.is_poisoned());

    assert_eq!(
        served_leaf(&tls, &resolver, "sni.test"),
        Some(sni_key.cert[0].as_ref().to_vec()),
        "a poisoned resolver must still serve a configured name"
    );
    let snapshot: serde_json::Value = serde_json::from_str(&resolver.snapshot_json()).unwrap();
    assert_eq!(snapshot["sniCertSelections"], 1);

    resolver.set_unknown_policy(UnknownSniPolicy::Default);
    assert!(resolver.remove_sni(&SniName::parse("sni.test").unwrap()));
    assert!(resolver.sni_names().is_empty());
    resolver.replace_default(Arc::clone(&sni_key));
    assert_eq!(
        resolver.default_cert_hash_base64(),
        Some(independent_leaf_digest(sni_key.cert[0].as_ref()))
    );
}
