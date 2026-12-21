//! SNI normalization, batching, PEM/DER parsing, and rustls ServerConfig wiring.

use super::*;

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

/// A server name in normalized form. Only [`SniName::parse`] makes one, so
/// the resolver's map and every edit to it hold names normalized exactly once.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct SniName(String);

impl SniName {
    /// Normalizes as [`normalize_sni_name`]; the error is the same detail.
    pub fn parse(server_name: &str) -> Result<Self, String> {
        normalize_sni_name(server_name).map(Self)
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl std::borrow::Borrow<str> for SniName {
    fn borrow(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Display for SniName {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl PartialEq<&str> for SniName {
    fn eq(&self, other: &&str) -> bool {
        self.0 == *other
    }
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
pub(super) fn wildcard_lookup_key(server_name: &str) -> Option<String> {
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
    originals_by_normalized: HashMap<SniName, String>,
}

impl SniNameBatch {
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns the normalized name, or an `E_INVALID_ARGUMENT: ...` error.
    pub fn admit(&mut self, server_name: &str) -> Result<SniName, String> {
        let normalized = SniName::parse(server_name)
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
pub(super) fn default_cert_hash(key: Option<&CertifiedKey>) -> Option<String> {
    let leaf = key?.cert.first()?;
    Some(crate::cert::sha256_base64(leaf.as_ref()))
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
