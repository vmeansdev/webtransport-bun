//! SNI resolution, PEM parsing, and live TLS resolver builders.

use super::*;

impl ResolvesServerCert for LiveServerCertResolver {
    fn resolve(&self, client_hello: ClientHello<'_>) -> Option<Arc<CertifiedKey>> {
        let inner = self.read();
        if let Some(server_name) = client_hello.server_name() {
            // A name that does not normalize can match no entry, so it is an
            // unknown name and follows the unknown-SNI policy.
            if let Ok(key) = normalize_server_name(server_name) {
                if let Some(cert) = inner.certs_by_name.get(&key) {
                    self.sni_cert_selections.fetch_add(1, Ordering::Relaxed);
                    return Some(Arc::clone(cert));
                }
                if let Some(wildcard_key) = wildcard_lookup_key(key.as_str())
                    && let Some(cert) = inner.certs_by_name.get(&wildcard_key)
                {
                    self.sni_cert_selections.fetch_add(1, Ordering::Relaxed);
                    return Some(Arc::clone(cert));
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

/// A server name in its canonical SNI-map form. Only `normalize_server_name`
/// and the wildcard key derived from one make it, so a map keyed by it holds
/// no name that skipped normalization, and nothing that takes one normalizes
/// again.
#[derive(Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub(crate) struct SniName(String);

impl SniName {
    pub(crate) fn as_str(&self) -> &str {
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

impl std::fmt::Debug for SniName {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Debug::fmt(&self.0, f)
    }
}

pub(crate) fn normalize_server_name(server_name: &str) -> std::result::Result<SniName, String> {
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
        return Ok(SniName(format!("*.{}", suffix)));
    }
    normalize_ascii_domain(normalized).map(SniName)
}

pub(super) fn normalize_ascii_domain(server_name: &str) -> std::result::Result<String, String> {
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

pub(super) fn validate_wildcard_server_name(server_name: &str) -> std::result::Result<(), String> {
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

pub(super) fn wildcard_lookup_key(server_name: &str) -> Option<SniName> {
    if server_name.starts_with("*.") {
        return None;
    }
    let (_, suffix) = server_name.split_once('.')?;
    if !suffix.contains('.') {
        return None;
    }
    Some(SniName(format!("*.{}", suffix)))
}

pub(super) fn parse_cert_chain(
    cert_pem: &str,
) -> std::result::Result<Vec<CertificateDer<'static>>, String> {
    let certs = CertificateDer::pem_slice_iter(cert_pem.as_bytes())
        .collect::<std::result::Result<Vec<_>, _>>()
        .map_err(|e| format!("failed to parse certificate PEM: {}", e))?;
    if certs.is_empty() {
        return Err("certificate PEM contained no certificates".to_string());
    }
    Ok(certs)
}

pub(super) fn parse_private_key(
    key_pem: &str,
) -> std::result::Result<PrivateKeyDer<'static>, String> {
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
    Ok((
        default_cert,
        certs_by_name,
        config.unknown_sni_policy.unwrap_or_default(),
    ))
}

impl ResolverConfig {
    pub(crate) fn validate(&self) -> std::result::Result<(), TlsRefusal> {
        let (no_cert, no_key) = (
            self.default_cert_pem.trim().is_empty(),
            self.default_key_pem.trim().is_empty(),
        );
        if (no_cert || no_key) && (!self.sni_certs.is_empty() || self.unknown_sni_policy.is_some())
        {
            return Err(TlsRefusal::invalid_argument(
                "server tls.sni and unknownSniPolicy require non-empty default certPem/keyPem",
            ));
        }
        if no_cert != no_key {
            return Err(TlsRefusal::invalid_argument(
                "tls.certPem and tls.keyPem must both be set or both omitted",
            ));
        }
        match (no_cert, self.self_signed) {
            (true, false) => Err(TlsRefusal::material(
                "empty tls.certPem and tls.keyPem need tls.selfSigned: true",
            )),
            (false, true) => Err(TlsRefusal::invalid_argument(
                "tls.selfSigned cannot be combined with tls.certPem and tls.keyPem",
            )),
            _ => Ok(()),
        }
    }
}

/// The resolver a server starts with.
pub(crate) fn build_server_resolver(
    config: &ResolverConfig,
) -> std::result::Result<Arc<LiveServerCertResolver>, TlsRefusal> {
    if config.self_signed {
        build_default_dev_resolver().map_err(TlsRefusal::material)
    } else {
        build_live_resolver_from_config(config)
    }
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

pub(crate) fn build_default_dev_resolver()
-> std::result::Result<Arc<LiveServerCertResolver>, String> {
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
