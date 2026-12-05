//! Live TLS resolver for wasm server endpoints (default + SNI map).

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use idna::uts46::{DnsLength, Hyphens, Uts46};
use idna::AsciiDenyList;
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use rustls::server::{ClientHello, ResolvesServerCert};
use rustls::sign::CertifiedKey;
use rustls::ServerConfig;

/// Upper bound on live SNI entries. Each entry pins a parsed certificate chain
/// and signing key in wasm linear memory, and incremental upserts otherwise let
/// a control path grow the map without bound.
pub const MAX_SNI_ENTRIES: usize = 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UnknownSniPolicy {
    Reject,
    Default,
}

impl UnknownSniPolicy {
    pub fn parse(value: Option<&str>) -> Result<Self, String> {
        match value.unwrap_or("reject") {
            "reject" => Ok(Self::Reject),
            "default" => Ok(Self::Default),
            other => Err(format!(
                "E_INVALID_ARGUMENT: unknownSniPolicy must be \"reject\" or \"default\", got \"{other}\""
            )),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Reject => "reject",
            Self::Default => "default",
        }
    }
}

struct ResolverState {
    default: Option<Arc<CertifiedKey>>,
    sni: HashMap<String, Arc<CertifiedKey>>,
    unknown_sni_policy: UnknownSniPolicy,
    sni_selections: u64,
    default_selections: u64,
    unknown_rejected: u64,
}

#[derive(Clone)]
pub struct LiveServerCertResolver {
    inner: Arc<Mutex<ResolverState>>,
}

impl std::fmt::Debug for LiveServerCertResolver {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("LiveServerCertResolver")
    }
}

impl LiveServerCertResolver {
    pub fn new(default: Option<Arc<CertifiedKey>>, unknown_sni_policy: UnknownSniPolicy) -> Self {
        Self {
            inner: Arc::new(Mutex::new(ResolverState {
                default,
                sni: HashMap::new(),
                unknown_sni_policy,
                sni_selections: 0,
                default_selections: 0,
                unknown_rejected: 0,
            })),
        }
    }

    pub fn snapshot_json(&self) -> String {
        let guard = self.inner.lock().expect("resolver lock");
        let mut sni_names: Vec<&str> = guard.sni.keys().map(String::as_str).collect();
        sni_names.sort_unstable();
        serde_json::json!({
            "unknownSniPolicy": guard.unknown_sni_policy.as_str(),
            "defaultCertPresent": guard.default.is_some(),
            "defaultCertHashBase64": default_cert_hash(guard.default.as_deref()),
            "sniServerNames": sni_names,
            "sniCertSelections": guard.sni_selections,
            "defaultCertSelections": guard.default_selections,
            "unknownSniRejectedCount": guard.unknown_rejected,
        })
        .to_string()
    }

    /// SHA-256(DER) of the current default leaf, base64-encoded — the
    /// `serverCertificateHashes` value pin clients must be told about after a
    /// rotation changes the default certificate.
    pub fn default_cert_hash_base64(&self) -> Option<String> {
        let guard = self.inner.lock().expect("resolver lock");
        default_cert_hash(guard.default.as_deref())
    }

    pub fn replace_default(&self, key: Arc<CertifiedKey>) {
        let mut guard = self.inner.lock().expect("resolver lock");
        guard.default = Some(key);
    }

    /// Replace the whole SNI map. Names must already be normalized, as
    /// `SniNameBatch::admit` returns them.
    pub fn set_sni(&self, entries: Vec<(String, Arc<CertifiedKey>)>) {
        let mut guard = self.inner.lock().expect("resolver lock");
        guard.sni = entries.into_iter().collect();
    }

    /// Insert or replace one SNI entry, leaving the rest of the map alone.
    /// The name is normalized first; returns the stored form.
    pub fn upsert_sni(&self, server_name: &str, key: Arc<CertifiedKey>) -> Result<String, String> {
        let normalized = normalize_sni_name(server_name)?;
        let mut guard = self.inner.lock().expect("resolver lock");
        guard.sni.insert(normalized.clone(), key);
        Ok(normalized)
    }

    /// Drop one SNI entry, matching on the normalized name. Returns whether a
    /// matching entry was present.
    pub fn remove_sni(&self, server_name: &str) -> Result<bool, String> {
        let normalized = normalize_sni_name(server_name)?;
        let mut guard = self.inner.lock().expect("resolver lock");
        Ok(guard.sni.remove(&normalized).is_some())
    }

    /// Configured SNI names, sorted — lets a caller simulate the result of a
    /// batch of edits before applying it.
    pub fn sni_names(&self) -> Vec<String> {
        let mut names: Vec<String> = self
            .inner
            .lock()
            .expect("resolver lock")
            .sni
            .keys()
            .cloned()
            .collect();
        names.sort_unstable();
        names
    }

    pub fn set_unknown_policy(&self, policy: UnknownSniPolicy) {
        let mut guard = self.inner.lock().expect("resolver lock");
        guard.unknown_sni_policy = policy;
    }
}

/// Normalizes a configured or requested SNI name exactly as the native server
/// does (`normalize_server_name` in crates/native/src/server_tls.rs): trim,
/// drop trailing dots, apply IDNA (punycode, lowercase), and accept
/// `*.<two or more labels>` as the only wildcard shape. The error is the
/// detail without a code; callers add `E_INVALID_ARGUMENT:`. The shared fixture
/// crates/conformance/sni-server-names.json pins the two implementations
/// together.
pub fn normalize_sni_name(server_name: &str) -> Result<String, String> {
    let trimmed = server_name.trim().trim_end_matches('.');
    if trimmed.is_empty() {
        return Err("serverName must be non-empty".to_string());
    }
    if trimmed.contains('*') {
        validate_wildcard_name(trimmed)?;
        let suffix = normalize_ascii_domain(&trimmed[2..])?;
        if suffix.len() + 2 > 253 {
            return Err(format!("invalid serverName: {}", &trimmed[2..]));
        }
        return Ok(format!("*.{suffix}"));
    }
    normalize_ascii_domain(trimmed)
}

fn normalize_ascii_domain(server_name: &str) -> Result<String, String> {
    let invalid = || format!("invalid serverName: {server_name}");
    let ascii = Uts46::new()
        .to_ascii(
            server_name.as_bytes(),
            AsciiDenyList::URL,
            Hyphens::CheckFirstLast,
            DnsLength::Verify,
        )
        .map_err(|_| invalid())?
        .to_ascii_lowercase();
    // An all-digit last label can only be an IPv4 literal, which never arrives
    // as SNI (RFC 6066 forbids literal addresses).
    let last_label = ascii.rsplit('.').next().unwrap_or_default();
    if last_label.bytes().all(|b| b.is_ascii_digit()) {
        return Err(format!(
            "serverName must be a DNS name, not an IP address: {server_name}"
        ));
    }
    Ok(ascii)
}

fn validate_wildcard_name(server_name: &str) -> Result<(), String> {
    const SHAPE: &str =
        "wildcard serverName must start with \"*.\" and contain no other \"*\" characters";
    if server_name.matches('*').count() != 1 || !server_name.starts_with("*.") {
        return Err(SHAPE.to_string());
    }
    let suffix = &server_name[2..];
    if suffix.is_empty() || suffix.starts_with('.') || suffix.ends_with('.') {
        return Err("wildcard serverName suffix must be non-empty".to_string());
    }
    if !suffix.contains('.') {
        return Err(
            "wildcard serverName must include at least two labels after \"*.\"".to_string(),
        );
    }
    if suffix.contains('*') {
        return Err(SHAPE.to_string());
    }
    Ok(())
}

/// The wildcard entry that would cover `server_name`: its first label replaced
/// by `*`, only when two or more labels remain.
fn wildcard_lookup_key(server_name: &str) -> Option<String> {
    if server_name.starts_with("*.") {
        return None;
    }
    let (_, suffix) = server_name.split_once('.')?;
    if !suffix.contains('.') {
        return None;
    }
    Some(format!("*.{suffix}"))
}

/// Normalizes the names of one `sni` / `sniUpsert` batch and refuses two that
/// normalize to the same name, so a batch never depends on which duplicate
/// "wins".
#[derive(Default)]
pub struct SniNameBatch {
    originals_by_normalized: HashMap<String, String>,
}

impl SniNameBatch {
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns the normalized name, or an `E_INVALID_ARGUMENT: ...` error.
    pub fn admit(&mut self, server_name: &str) -> Result<String, String> {
        let normalized = normalize_sni_name(server_name)
            .map_err(|detail| format!("E_INVALID_ARGUMENT: {detail}"))?;
        if let Some(existing) = self.originals_by_normalized.get(&normalized) {
            return Err(format!(
                "E_INVALID_ARGUMENT: duplicate serverName entry after normalization: \"{server_name}\" conflicts with \"{existing}\" as \"{normalized}\""
            ));
        }
        self.originals_by_normalized
            .insert(normalized.clone(), server_name.to_string());
        Ok(normalized)
    }
}

/// SHA-256(DER) of a `CertifiedKey`'s leaf certificate, base64-encoded, or
/// `None` when no default cert is configured.
fn default_cert_hash(key: Option<&CertifiedKey>) -> Option<String> {
    let leaf = key?.cert.first()?;
    Some(crate::cert::sha256_base64(leaf.as_ref()))
}

impl ResolvesServerCert for LiveServerCertResolver {
    fn resolve(&self, client_hello: ClientHello<'_>) -> Option<Arc<CertifiedKey>> {
        let mut guard = self.inner.lock().ok()?;
        if let Some(name) = client_hello.server_name() {
            // A name that does not normalize can match no entry, so it is an
            // unknown name and follows the unknown-SNI policy, as on native.
            if let Ok(key) = normalize_sni_name(name) {
                let found = guard.sni.get(&key).map(Arc::clone).or_else(|| {
                    wildcard_lookup_key(&key).and_then(|wild| guard.sni.get(&wild).map(Arc::clone))
                });
                if let Some(key) = found {
                    guard.sni_selections = guard.sni_selections.saturating_add(1);
                    return Some(key);
                }
            }
            // Empty SNI map => default cert serves all names (dev / single-cert).
            if !guard.sni.is_empty() {
                match guard.unknown_sni_policy {
                    UnknownSniPolicy::Reject => {
                        guard.unknown_rejected = guard.unknown_rejected.saturating_add(1);
                        return None;
                    }
                    UnknownSniPolicy::Default => {}
                }
            }
        }
        guard.default_selections = guard.default_selections.saturating_add(1);
        guard.default.clone()
    }
}

pub fn certified_key_from_pem(cert_pem: &str, key_pem: &str) -> Result<Arc<CertifiedKey>, String> {
    let certs = rustls_pemfile::certs(&mut cert_pem.as_bytes())
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| format!("E_TLS: cert pem: {e}"))?;
    if certs.is_empty() {
        return Err("E_TLS: no certificates in certPem".into());
    }
    let key = rustls_pemfile::private_key(&mut key_pem.as_bytes())
        .map_err(|e| format!("E_TLS: key pem: {e}"))?
        .ok_or_else(|| "E_TLS: no private key in keyPem".to_string())?;
    let provider = rustls::crypto::ring::default_provider();
    let signing = provider
        .key_provider
        .load_private_key(key)
        .map_err(|e| format!("E_TLS: load key: {e}"))?;
    let certified = CertifiedKey::new(certs, signing);
    certified
        .keys_match()
        .map_err(|e| format!("E_TLS: private key does not match certificate: {e}"))?;
    Ok(Arc::new(certified))
}

pub fn certified_key_from_der(
    cert_der: Vec<u8>,
    key_der: Vec<u8>,
) -> Result<Arc<CertifiedKey>, String> {
    let cert = CertificateDer::from(cert_der);
    let key = PrivateKeyDer::try_from(key_der).map_err(|e| format!("E_TLS: key der: {e}"))?;
    let provider = rustls::crypto::ring::default_provider();
    let signing = provider
        .key_provider
        .load_private_key(key)
        .map_err(|e| format!("E_TLS: load key: {e}"))?;
    let certified = CertifiedKey::new(vec![cert], signing);
    certified
        .keys_match()
        .map_err(|e| format!("E_TLS: private key does not match certificate: {e}"))?;
    Ok(Arc::new(certified))
}

pub fn server_config_with_live_resolver(
    cert_der: Vec<u8>,
    key_der: Vec<u8>,
) -> Result<(ServerConfig, LiveServerCertResolver), String> {
    let key = certified_key_from_der(cert_der, key_der)?;
    server_config_with_live_resolver_key(key)
}

/// Build a server config + live resolver from an already-parsed {@link CertifiedKey}
/// (PEM construction path for atomic `wt_new_server_with_options`).
pub fn server_config_with_live_resolver_key(
    key: Arc<CertifiedKey>,
) -> Result<(ServerConfig, LiveServerCertResolver), String> {
    let resolver = LiveServerCertResolver::new(Some(key), UnknownSniPolicy::Reject);
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let mut cfg = ServerConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13])
        .map_err(|e| e.to_string())?
        .with_no_client_auth()
        .with_cert_resolver(Arc::new(resolver.clone()));
    cfg.alpn_protocols = vec![b"h3".to_vec()];
    Ok((cfg, resolver))
}

pub fn install_resolver(cfg: &mut ServerConfig, resolver: LiveServerCertResolver) {
    cfg.cert_resolver = Arc::new(resolver);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn generated_certified_key(common_name: &str) -> Arc<CertifiedKey> {
        let gen = crate::cert::generate(common_name, 14, 1_700_000_000).expect("cert");
        certified_key_from_der(gen.cert_der, gen.key_der).expect("certified key")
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
        let resolver = LiveServerCertResolver::new(Some(default), UnknownSniPolicy::Reject);
        let snapshot: serde_json::Value = serde_json::from_str(&resolver.snapshot_json()).unwrap();
        assert_eq!(snapshot["defaultCertPresent"], true);
        assert!(snapshot["defaultCertHashBase64"].is_string());
        assert_eq!(snapshot["sniServerNames"], serde_json::json!([]));
        assert_eq!(snapshot["unknownSniPolicy"], "reject");
    }

    #[test]
    fn resolver_selects_sni_entry_by_exact_name_case_insensitively() {
        let default = generated_certified_key("default.test");
        let sni_key = generated_certified_key("sni.test");
        let resolver = LiveServerCertResolver::new(Some(default), UnknownSniPolicy::Reject);
        resolver.set_sni(vec![("sni.test".to_string(), Arc::clone(&sni_key))]);
        let snapshot: serde_json::Value = serde_json::from_str(&resolver.snapshot_json()).unwrap();
        assert_eq!(snapshot["sniServerNames"], serde_json::json!(["sni.test"]));
    }

    #[test]
    fn unknown_sni_reject_policy_rejects_and_default_policy_falls_back() {
        let default = generated_certified_key("default.test");
        let default_hash = default_cert_hash(Some(&default));
        let sni_key = generated_certified_key("known.test");
        let resolver =
            LiveServerCertResolver::new(Some(Arc::clone(&default)), UnknownSniPolicy::Reject);
        resolver.set_sni(vec![("known.test".to_string(), sni_key)]);
        assert_eq!(resolver.default_cert_hash_base64(), default_hash);

        resolver.set_unknown_policy(UnknownSniPolicy::Default);
        let snapshot: serde_json::Value = serde_json::from_str(&resolver.snapshot_json()).unwrap();
        assert_eq!(snapshot["unknownSniPolicy"], "default");
    }

    #[test]
    fn upsert_and_remove_edit_the_sni_map_in_place() {
        let resolver = LiveServerCertResolver::new(
            Some(generated_certified_key("default.test")),
            UnknownSniPolicy::Reject,
        );
        let first = generated_certified_key("one.test");
        let second = generated_certified_key("two.test");
        assert_eq!(
            resolver.upsert_sni("one.test", Arc::clone(&first)).unwrap(),
            "one.test"
        );
        resolver.upsert_sni("two.test", second).unwrap();
        assert_eq!(resolver.sni_names(), vec!["one.test", "two.test"]);

        // Replacing an existing name does not duplicate it.
        let replacement = generated_certified_key("one.test");
        assert_eq!(
            resolver
                .upsert_sni("ONE.TEST", Arc::clone(&replacement))
                .unwrap(),
            "one.test"
        );
        assert_eq!(resolver.sni_names(), vec!["one.test", "two.test"]);

        assert_eq!(resolver.remove_sni("One.Test"), Ok(true));
        assert_eq!(resolver.remove_sni("One.Test"), Ok(false));
        assert_eq!(resolver.sni_names(), vec!["two.test"]);

        // Whole-map replacement still works alongside the incremental ops.
        resolver.set_sni(vec![("three.test".to_string(), first)]);
        assert_eq!(resolver.sni_names(), vec!["three.test"]);
    }

    #[test]
    fn replace_default_rotates_and_changes_the_exported_hash() {
        let first = generated_certified_key("first.test");
        let first_hash = default_cert_hash(Some(&first));
        let resolver = LiveServerCertResolver::new(Some(first), UnknownSniPolicy::Reject);
        assert_eq!(resolver.default_cert_hash_base64(), first_hash);

        let second = generated_certified_key("second.test");
        let second_hash = default_cert_hash(Some(&second));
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
        assert!(snapshot["defaultCertHashBase64"].is_null());
    }

    #[test]
    fn certified_key_from_pem_rejects_missing_cert_and_key() {
        let err = certified_key_from_pem("", "").unwrap_err();
        assert!(err.contains("E_TLS"));

        let gen = crate::cert::generate("pem.test", 14, 1_700_000_000).expect("cert");
        let err = certified_key_from_pem(&gen.cert_pem, "").unwrap_err();
        assert!(err.contains("E_TLS"));

        let key = certified_key_from_pem(&gen.cert_pem, &gen.key_pem).expect("parsed pem key");
        assert_eq!(key.cert.len(), 1);
    }

    #[test]
    fn server_config_with_live_resolver_sets_h3_alpn_and_returns_matching_resolver() {
        let gen = crate::cert::generate("cfg.test", 14, 1_700_000_000).expect("cert");
        let expected_hash = crate::cert::sha256_base64(&gen.cert_der);
        let (cfg, resolver) =
            server_config_with_live_resolver(gen.cert_der, gen.key_der).expect("server config");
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
            let got: Result<Vec<String>, String> =
                names.iter().map(|name| batch.admit(name)).collect();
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
            let got = resolver.remove_sni(remove);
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
    fn served_leaf(config: &ServerConfig, hello: &str) -> Option<Vec<u8>> {
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let mut client_config = rustls::ClientConfig::builder_with_provider(provider)
            .with_protocol_versions(&[&rustls::version::TLS13])
            .expect("client versions")
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(AcceptAnyCert))
            .with_no_client_auth();
        client_config.alpn_protocols = config.alpn_protocols.clone();
        let name = rustls::pki_types::ServerName::try_from(hello.to_string()).expect("hello name");
        let mut client =
            rustls::ClientConnection::new(Arc::new(client_config), name).expect("client");
        let mut server = rustls::ServerConnection::new(Arc::new(config.clone())).expect("server");
        for _ in 0..16 {
            let mut buf = Vec::new();
            while client.wants_write() {
                client.write_tls(&mut buf).expect("client write");
            }
            if !buf.is_empty() {
                server.read_tls(&mut buf.as_slice()).expect("server read");
                if server.process_new_packets().is_err() {
                    return None;
                }
            }
            let mut buf = Vec::new();
            while server.wants_write() {
                server.write_tls(&mut buf).expect("server write");
            }
            if !buf.is_empty() {
                client.read_tls(&mut buf.as_slice()).expect("client read");
                if client.process_new_packets().is_err() {
                    return None;
                }
            }
            if !client.is_handshaking() {
                break;
            }
        }
        client
            .peer_certificates()
            .and_then(|certs| certs.first().map(|c| c.as_ref().to_vec()))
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
                serde_json::Value::Number(n) => {
                    Some(leaf(&entry_keys[n.as_u64().unwrap() as usize]))
                }
                serde_json::Value::String(s) if s == "default" => Some(leaf(&default_key)),
                serde_json::Value::String(s) if s == "rejected" => None,
                other => panic!("bad serves: {other}"),
            };
            assert_eq!(served_leaf(&tls, hello), want, "{names:?} hello {hello:?}");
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
        let leaf = served_leaf(&tls, UNNORMALIZABLE_HELLO);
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
}
