use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, RwLock};

use idna::uts46::{DnsLength, Hyphens, Uts46};
use idna::AsciiDenyList;
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use rustls::server::{ClientHello, ResolvesServerCert};
use rustls::sign::CertifiedKey;

/// A refused TLS configuration together with the stable `E_*` code it maps to:
/// `E_TLS` when the certificate/key material is unusable, `E_INVALID_ARGUMENT`
/// when the request itself is malformed, `E_LIMIT_EXCEEDED` when the SNI map
/// would pass its entry cap, `E_UNSUPPORTED_ARGUMENT` when the option is not
/// available on this build.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct TlsRefusal {
    pub(crate) code: &'static str,
    pub(crate) detail: String,
}

/// Most SNI entries a server's certificate map may hold, so a caller cannot
/// grow parsed key material without bound.
pub(crate) const MAX_SNI_ENTRIES: usize = 1024;

impl TlsRefusal {
    pub(crate) fn material(detail: impl Into<String>) -> Self {
        Self {
            code: "E_TLS",
            detail: detail.into(),
        }
    }

    pub(crate) fn invalid_argument(detail: impl Into<String>) -> Self {
        Self {
            code: "E_INVALID_ARGUMENT",
            detail: detail.into(),
        }
    }

    pub(crate) fn limit_exceeded(detail: impl Into<String>) -> Self {
        Self {
            code: "E_LIMIT_EXCEEDED",
            detail: detail.into(),
        }
    }

    pub(crate) fn internal(detail: impl Into<String>) -> Self {
        Self {
            code: "E_INTERNAL",
            detail: detail.into(),
        }
    }

    pub(crate) fn unsupported_argument(detail: impl Into<String>) -> Self {
        Self {
            code: "E_UNSUPPORTED_ARGUMENT",
            detail: detail.into(),
        }
    }
}

impl std::fmt::Display for TlsRefusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.code, self.detail)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum UnknownSniPolicy {
    Reject,
    Default,
}

#[derive(Clone, Debug)]
pub(crate) struct SniCertConfig {
    pub(crate) server_name: String,
    pub(crate) cert_pem: String,
    pub(crate) key_pem: String,
}

#[derive(Clone, Debug)]
pub(crate) struct ResolverConfig {
    pub(crate) default_cert_pem: String,
    pub(crate) default_key_pem: String,
    pub(crate) sni_certs: Vec<SniCertConfig>,
    pub(crate) unknown_sni_policy: UnknownSniPolicy,
}

/// A validated partial TLS update. `None` / empty fields leave that part of
/// the live configuration as it is; names are already normalized.
#[derive(Default)]
pub(crate) struct ResolverPatch {
    pub(crate) default_cert: Option<Arc<CertifiedKey>>,
    pub(crate) unknown_sni_policy: Option<UnknownSniPolicy>,
    pub(crate) replace_sni: Option<HashMap<String, Arc<CertifiedKey>>>,
    pub(crate) remove_sni: Vec<String>,
    pub(crate) upsert_sni: HashMap<String, Arc<CertifiedKey>>,
}

type ParsedResolverConfig = (
    Arc<CertifiedKey>,
    HashMap<String, Arc<CertifiedKey>>,
    UnknownSniPolicy,
);

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ResolverTlsSnapshot {
    pub(crate) sni_server_names: Vec<String>,
    pub(crate) unknown_sni_policy: UnknownSniPolicy,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ResolverMetricsSnapshot {
    pub(crate) sni_cert_selections: u64,
    pub(crate) default_cert_selections: u64,
    pub(crate) unknown_sni_rejected_count: u64,
}

#[derive(Clone)]
struct ResolverSnapshot {
    default_cert: Arc<CertifiedKey>,
    certs_by_name: HashMap<String, Arc<CertifiedKey>>,
    unknown_sni_policy: UnknownSniPolicy,
}

impl std::fmt::Debug for ResolverSnapshot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ResolverSnapshot")
            .field("default_cert", &"<redacted>")
            .field(
                "certs_by_name",
                &self.certs_by_name.keys().collect::<Vec<_>>(),
            )
            .finish()
    }
}

#[derive(Debug)]
pub(crate) struct LiveServerCertResolver {
    inner: RwLock<ResolverSnapshot>,
    sni_cert_selections: AtomicU64,
    default_cert_selections: AtomicU64,
    unknown_sni_rejected_count: AtomicU64,
}

impl LiveServerCertResolver {
    pub(crate) fn new(
        default_cert: Arc<CertifiedKey>,
        certs_by_name: HashMap<String, Arc<CertifiedKey>>,
        unknown_sni_policy: UnknownSniPolicy,
    ) -> Self {
        Self {
            inner: RwLock::new(ResolverSnapshot {
                default_cert,
                certs_by_name,
                unknown_sni_policy,
            }),
            sni_cert_selections: AtomicU64::new(0),
            default_cert_selections: AtomicU64::new(0),
            unknown_sni_rejected_count: AtomicU64::new(0),
        }
    }

    pub(crate) fn replace_default(
        &self,
        default_cert: Arc<CertifiedKey>,
    ) -> std::result::Result<(), String> {
        let mut inner = self
            .inner
            .write()
            .map_err(|_| "server cert resolver lock poisoned".to_string())?;
        inner.default_cert = default_cert;
        Ok(())
    }

    /// Applies a validated TLS patch under one write lock: whole-map
    /// replacement, then removals (checked against the map after the
    /// replacement), then upserts, with the cap enforced on the resulting
    /// map. A refusal returns before anything is stored.
    pub(crate) fn apply_patch(&self, patch: ResolverPatch) -> std::result::Result<(), TlsRefusal> {
        let mut inner = self
            .inner
            .write()
            .map_err(|_| TlsRefusal::internal("server cert resolver lock poisoned"))?;
        let mut next = match patch.replace_sni {
            Some(replacement) => replacement,
            None => inner.certs_by_name.clone(),
        };
        if let Some(unknown) = patch
            .remove_sni
            .iter()
            .find(|name| !next.contains_key(name.as_str()))
        {
            return Err(TlsRefusal::invalid_argument(format!(
                "unknown serverName entry: {unknown}"
            )));
        }
        for name in &patch.remove_sni {
            next.remove(name);
        }
        next.extend(patch.upsert_sni);
        if next.len() > MAX_SNI_ENTRIES {
            return Err(sni_cap_refusal());
        }
        if let Some(default_cert) = patch.default_cert {
            inner.default_cert = default_cert;
        }
        if let Some(policy) = patch.unknown_sni_policy {
            inner.unknown_sni_policy = policy;
        }
        inner.certs_by_name = next;
        Ok(())
    }

    pub(crate) fn replace_sni_certs(
        &self,
        certs_by_name: HashMap<String, Arc<CertifiedKey>>,
    ) -> std::result::Result<(), String> {
        let mut inner = self
            .inner
            .write()
            .map_err(|_| "server cert resolver lock poisoned".to_string())?;
        inner.certs_by_name = certs_by_name;
        Ok(())
    }

    pub(crate) fn upsert_sni_cert(
        &self,
        server_name: &str,
        certified_key: Arc<CertifiedKey>,
    ) -> std::result::Result<String, TlsRefusal> {
        let normalized =
            normalize_server_name(server_name).map_err(TlsRefusal::invalid_argument)?;
        let mut inner = self
            .inner
            .write()
            .map_err(|_| TlsRefusal::internal("server cert resolver lock poisoned"))?;
        if !inner.certs_by_name.contains_key(&normalized)
            && inner.certs_by_name.len() >= MAX_SNI_ENTRIES
        {
            return Err(sni_cap_refusal());
        }
        inner
            .certs_by_name
            .insert(normalized.clone(), certified_key);
        Ok(normalized)
    }

    pub(crate) fn remove_sni_cert(&self, server_name: &str) -> std::result::Result<bool, String> {
        let normalized = normalize_server_name(server_name)?;
        let mut inner = self
            .inner
            .write()
            .map_err(|_| "server cert resolver lock poisoned".to_string())?;
        Ok(inner.certs_by_name.remove(&normalized).is_some())
    }

    pub(crate) fn set_unknown_sni_policy(
        &self,
        unknown_sni_policy: UnknownSniPolicy,
    ) -> std::result::Result<(), String> {
        let mut inner = self
            .inner
            .write()
            .map_err(|_| "server cert resolver lock poisoned".to_string())?;
        inner.unknown_sni_policy = unknown_sni_policy;
        Ok(())
    }

    pub(crate) fn tls_snapshot(&self) -> std::result::Result<ResolverTlsSnapshot, String> {
        let inner = self
            .inner
            .read()
            .map_err(|_| "server cert resolver lock poisoned".to_string())?;
        let mut sni_server_names = inner.certs_by_name.keys().cloned().collect::<Vec<_>>();
        sni_server_names.sort();
        Ok(ResolverTlsSnapshot {
            sni_server_names,
            unknown_sni_policy: inner.unknown_sni_policy,
        })
    }

    #[cfg(test)]
    pub(crate) fn default_cert_for_test(&self) -> Arc<CertifiedKey> {
        Arc::clone(&self.inner.read().expect("resolver lock").default_cert)
    }

    pub(crate) fn metrics_snapshot(&self) -> ResolverMetricsSnapshot {
        ResolverMetricsSnapshot {
            sni_cert_selections: self.sni_cert_selections.load(Ordering::Relaxed),
            default_cert_selections: self.default_cert_selections.load(Ordering::Relaxed),
            unknown_sni_rejected_count: self.unknown_sni_rejected_count.load(Ordering::Relaxed),
        }
    }
}

impl ResolvesServerCert for LiveServerCertResolver {
    fn resolve(&self, client_hello: ClientHello<'_>) -> Option<Arc<CertifiedKey>> {
        let inner = self.inner.read().ok()?;
        if let Some(server_name) = client_hello.server_name() {
            // A name that does not normalize can match no entry, so it is an
            // unknown name and follows the unknown-SNI policy.
            if let Ok(key) = normalize_server_name(server_name) {
                if let Some(cert) = inner.certs_by_name.get(&key) {
                    self.sni_cert_selections.fetch_add(1, Ordering::Relaxed);
                    return Some(Arc::clone(cert));
                }
                if let Some(wildcard_key) = wildcard_lookup_key(&key) {
                    if let Some(cert) = inner.certs_by_name.get(&wildcard_key) {
                        self.sni_cert_selections.fetch_add(1, Ordering::Relaxed);
                        return Some(Arc::clone(cert));
                    }
                }
            }
            if !inner.certs_by_name.is_empty()
                && inner.unknown_sni_policy == UnknownSniPolicy::Reject
            {
                self.unknown_sni_rejected_count
                    .fetch_add(1, Ordering::Relaxed);
                return None;
            }
        }
        self.default_cert_selections.fetch_add(1, Ordering::Relaxed);
        Some(Arc::clone(&inner.default_cert))
    }
}

pub(crate) fn normalize_server_name(server_name: &str) -> std::result::Result<String, String> {
    let normalized = server_name.trim().trim_end_matches('.');
    if normalized.is_empty() {
        return Err("serverName must be non-empty".to_string());
    }
    if normalized.contains('*') {
        validate_wildcard_server_name(normalized)?;
        let suffix = normalize_ascii_domain(&normalized[2..])?;
        if suffix.len() + 2 > 253 {
            return Err(format!("invalid serverName: {}", &normalized[2..]));
        }
        return Ok(format!("*.{}", suffix));
    }
    normalize_ascii_domain(normalized)
}

fn normalize_ascii_domain(server_name: &str) -> std::result::Result<String, String> {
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

fn validate_wildcard_server_name(server_name: &str) -> std::result::Result<(), String> {
    if server_name.matches('*').count() != 1 || !server_name.starts_with("*.") {
        return Err(
            "wildcard serverName must start with \"*.\" and contain no other \"*\" characters"
                .to_string(),
        );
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
        return Err(
            "wildcard serverName must start with \"*.\" and contain no other \"*\" characters"
                .to_string(),
        );
    }
    Ok(())
}

fn wildcard_lookup_key(server_name: &str) -> Option<String> {
    if server_name.starts_with("*.") {
        return None;
    }
    let (_, suffix) = server_name.split_once('.')?;
    if !suffix.contains('.') {
        return None;
    }
    Some(format!("*.{}", suffix))
}

fn parse_cert_chain(cert_pem: &str) -> std::result::Result<Vec<CertificateDer<'static>>, String> {
    let certs = CertificateDer::pem_slice_iter(cert_pem.as_bytes())
        .collect::<std::result::Result<Vec<_>, _>>()
        .map_err(|e| format!("failed to parse certificate PEM: {}", e))?;
    if certs.is_empty() {
        return Err("certificate PEM contained no certificates".to_string());
    }
    Ok(certs)
}

fn parse_private_key(key_pem: &str) -> std::result::Result<PrivateKeyDer<'static>, String> {
    PrivateKeyDer::from_pem_slice(key_pem.as_bytes()).map_err(|error| match error {
        rustls::pki_types::pem::Error::NoItemsFound => {
            "private key PEM contained no private key".to_string()
        }
        _ => format!("failed to parse private key PEM: {}", error),
    })
}

pub(crate) fn parse_certified_key(
    cert_pem: &str,
    key_pem: &str,
) -> std::result::Result<Arc<CertifiedKey>, String> {
    let cert_chain = parse_cert_chain(cert_pem)?;
    let key_der = parse_private_key(key_pem)?;
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let certified_key = CertifiedKey::from_der(cert_chain, key_der, &provider)
        .map_err(|e| format!("failed to build certified key: {}", e))?;
    Ok(Arc::new(certified_key))
}

pub(crate) fn build_server_tls_config(
    resolver: Arc<LiveServerCertResolver>,
) -> std::result::Result<rustls::ServerConfig, String> {
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let mut tls_config = rustls::ServerConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13])
        .map_err(|e| format!("failed to build TLS versions: {}", e))?
        .with_no_client_auth()
        .with_cert_resolver(resolver);
    tls_config.alpn_protocols = vec![wtransport::proto::WEBTRANSPORT_ALPN.to_vec()];
    Ok(tls_config)
}

pub(crate) fn build_live_resolver_from_pem(
    cert_pem: &str,
    key_pem: &str,
) -> std::result::Result<Arc<LiveServerCertResolver>, String> {
    let default_cert = parse_certified_key(cert_pem, key_pem)?;
    Ok(Arc::new(LiveServerCertResolver::new(
        default_cert,
        HashMap::new(),
        UnknownSniPolicy::Reject,
    )))
}

pub(crate) fn sni_cap_refusal() -> TlsRefusal {
    TlsRefusal::limit_exceeded(format!("sni map exceeds the {MAX_SNI_ENTRIES} entry cap"))
}

pub(crate) fn parse_resolver_config(
    config: &ResolverConfig,
) -> std::result::Result<ParsedResolverConfig, TlsRefusal> {
    if config.sni_certs.len() > MAX_SNI_ENTRIES {
        return Err(sni_cap_refusal());
    }
    let default_cert = parse_certified_key(&config.default_cert_pem, &config.default_key_pem)
        .map_err(TlsRefusal::material)?;
    let mut certs_by_name = HashMap::new();
    let mut original_names_by_normalized = HashMap::new();
    for sni_cert in &config.sni_certs {
        let server_name =
            normalize_server_name(&sni_cert.server_name).map_err(TlsRefusal::invalid_argument)?;
        if let Some(existing_original) = original_names_by_normalized.get(&server_name) {
            return Err(TlsRefusal::invalid_argument(format!(
                "duplicate serverName entry after normalization: \"{}\" conflicts with \"{}\" as \"{}\"",
                sni_cert.server_name, existing_original, server_name
            )));
        }
        let certified_key = parse_certified_key(&sni_cert.cert_pem, &sni_cert.key_pem)
            .map_err(TlsRefusal::material)?;
        original_names_by_normalized.insert(server_name.clone(), sni_cert.server_name.clone());
        certs_by_name.insert(server_name, certified_key);
    }
    Ok((default_cert, certs_by_name, config.unknown_sni_policy))
}

pub(crate) fn build_live_resolver_from_config(
    config: &ResolverConfig,
) -> std::result::Result<Arc<LiveServerCertResolver>, TlsRefusal> {
    let (default_cert, certs_by_name, unknown_sni_policy) = parse_resolver_config(config)?;
    Ok(Arc::new(LiveServerCertResolver::new(
        default_cert,
        certs_by_name,
        unknown_sni_policy,
    )))
}

pub(crate) fn build_default_dev_resolver(
) -> std::result::Result<Arc<LiveServerCertResolver>, String> {
    let identity = wtransport::Identity::self_signed(["localhost", "127.0.0.1", "::1"])
        .map_err(|e| format!("failed to create identity: {:?}", e))?;
    let cert_pem = identity
        .certificate_chain()
        .as_slice()
        .iter()
        .map(wtransport::tls::Certificate::to_pem)
        .collect::<Vec<_>>()
        .join("");
    build_live_resolver_from_pem(&cert_pem, &identity.private_key().to_secret_pem())
}

#[cfg(test)]
mod tests {
    use super::{
        build_default_dev_resolver, build_live_resolver_from_config, build_server_tls_config,
        normalize_server_name, parse_certified_key, parse_private_key, parse_resolver_config,
        wildcard_lookup_key, LiveServerCertResolver, ResolverConfig, SniCertConfig,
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
            "unexpected error: {}",
            err
        );
        assert!(!err.contains("BEGIN"), "error leaked key material: {}", err);
    }

    #[test]
    fn parse_certified_key_rejects_malformed_key_material() {
        let malformed =
            "-----BEGIN EC PRIVATE KEY-----\nbm90IGEga2V5\n-----END EC PRIVATE KEY-----\n";
        let err =
            parse_certified_key(EC_CERT_PEM, malformed).expect_err("expected malformed key error");
        assert!(
            !err.contains("bm90IGEga2V5"),
            "error leaked key bytes: {}",
            err
        );
        assert!(!err.is_empty());
    }

    #[test]
    fn parse_certified_key_rejects_certificate_used_as_key() {
        let err = parse_certified_key(EC_CERT_PEM, EC_CERT_PEM).expect_err("expected key error");
        assert_eq!(err, "private key PEM contained no private key");
    }

    #[test]
    fn parse_certified_key_rejects_missing_certificates() {
        let err = parse_certified_key("", "").expect_err("expected parse error");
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
        assert_eq!(
            tls_config.alpn_protocols,
            vec![wtransport::proto::WEBTRANSPORT_ALPN.to_vec()]
        );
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
        assert!(err
            .detail
            .contains("duplicate serverName entry after normalization"));
        assert!(err.detail.contains("\"FOO.test\""));
        assert!(err.detail.contains("\"foo.test\""));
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
        certs_by_name.insert("z.example".to_string(), Arc::clone(&default_cert));
        certs_by_name.insert("a.example".to_string(), Arc::clone(&default_cert));
        let resolver =
            LiveServerCertResolver::new(default_cert, certs_by_name, UnknownSniPolicy::Default);
        let snapshot = resolver.tls_snapshot().expect("tls snapshot");
        assert_eq!(
            snapshot.sni_server_names,
            vec!["a.example".to_string(), "z.example".to_string()]
        );
        assert_eq!(snapshot.unknown_sni_policy, UnknownSniPolicy::Default);
    }

    #[test]
    fn normalize_server_name_accepts_valid_wildcard() {
        assert_eq!(
            normalize_server_name("*.Example.COM.").expect("normalized wildcard"),
            "*.example.com"
        );
        assert_eq!(
            normalize_server_name("*.bücher.example").expect("normalized wildcard idna"),
            "*.xn--bcher-kva.example"
        );
    }

    #[test]
    fn normalize_server_name_applies_idna_to_unicode_hostnames() {
        assert_eq!(
            normalize_server_name("BÜCHER.example").expect("normalized exact idna"),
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
            wildcard_lookup_key("api.example.com").as_deref(),
            Some("*.example.com")
        );
        assert_eq!(
            wildcard_lookup_key("api.dev.example.com").as_deref(),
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

    fn config_for(
        names: &[String],
        policy: UnknownSniPolicy,
    ) -> (ResolverConfig, Vec<String>, String) {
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
            let got = normalize_server_name(input);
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
                    let mut keys = certs.keys().cloned().collect::<Vec<_>>();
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
        for row in rules()["removals"].as_array().expect("removals") {
            let names = strings(&row["configured"]);
            let remove = row["remove"].as_str().expect("remove");
            let (config, _, _) = config_for(&names, UnknownSniPolicy::Reject);
            let resolver = build_live_resolver_from_config(&config).expect("resolver");
            let got = resolver.remove_sni_cert(remove);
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
    fn served_leaf(config: &rustls::ServerConfig, hello: &str) -> Option<Vec<u8>> {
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
                _ => UnknownSniPolicy::Reject,
            };
            let hello = row["hello"].as_str().expect("hello");
            let (config, leaves, default_pem) = config_for(&names, policy);
            let resolver = build_live_resolver_from_config(&config).expect("resolver");
            let tls = build_server_tls_config(resolver).expect("tls config");
            let got = served_leaf(&tls, hello);
            let want = match &row["serves"] {
                serde_json::Value::Number(n) => {
                    Some(leaf_der(&leaves[n.as_u64().unwrap() as usize]))
                }
                serde_json::Value::String(s) if s == "default" => Some(leaf_der(&default_pem)),
                serde_json::Value::String(s) if s == "rejected" => None,
                other => panic!("bad serves: {other}"),
            };
            assert_eq!(got, want, "{names:?} hello {hello:?}");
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
        assert_eq!(metrics.default_cert_selections, 1);
        assert_eq!(metrics.unknown_sni_rejected_count, 0);
    }

    #[test]
    fn unnormalizable_client_name_is_rejected_and_counted_under_the_reject_policy() {
        let names = vec!["known.example".to_string()];
        let (leaf, metrics, _) = unnormalizable_hello_handshake(&names, UnknownSniPolicy::Reject);
        assert_eq!(leaf, None);
        assert_eq!(metrics.unknown_sni_rejected_count, 1);
        assert_eq!(metrics.default_cert_selections, 0);
    }

    #[test]
    fn unnormalizable_client_name_gets_the_default_cert_when_no_sni_entries_exist() {
        let (leaf, metrics, default_leaf) =
            unnormalizable_hello_handshake(&[], UnknownSniPolicy::Reject);
        assert_eq!(leaf, Some(default_leaf));
        assert_eq!(metrics.default_cert_selections, 1);
        assert_eq!(metrics.unknown_sni_rejected_count, 0);
    }
}
