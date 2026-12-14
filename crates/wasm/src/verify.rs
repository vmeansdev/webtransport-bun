//! Client-side certificate verification for the wasm backend.
//!
//! Mirrors the browser's `serverCertificateHashes` trust model: the server's
//! end-entity certificate is pinned by the SHA-256 of its DER encoding instead
//! of chain/name validation. The short-lived X.509 metadata policy and TLS 1.3
//! handshake signature are still verified, so this is NOT an accept-anything
//! path.

use std::collections::HashMap;
use std::sync::Arc;

use x509_parser::oid_registry::{
    OID_EC_P256, OID_KEY_TYPE_EC_PUBLIC_KEY, OID_SIG_ECDSA_WITH_SHA256,
};
use x509_parser::x509::X509Version;

const MAX_PINNED_CERT_VALIDITY_SECS: i64 = 14 * 24 * 60 * 60;
const INVALID_CERT_HASH: &str = "E_TLS: invalid server certificate hash";

fn application_verification_failure() -> rustls::Error {
    rustls::Error::InvalidCertificate(rustls::CertificateError::ApplicationVerificationFailure)
}

fn format_verify_error(err: impl std::fmt::Display) -> String {
    err.to_string()
}

fn ensure_p256_signature_scheme(scheme: rustls::SignatureScheme) -> Result<(), rustls::Error> {
    if scheme != rustls::SignatureScheme::ECDSA_NISTP256_SHA256 {
        return Err(application_verification_failure());
    }
    Ok(())
}

fn certificate_satisfies_pin_policy(der: &[u8], now: rustls::pki_types::UnixTime) -> bool {
    let Ok((remaining, cert)) = x509_parser::parse_x509_certificate(der) else {
        return false;
    };
    if !remaining.is_empty() || cert.version() != X509Version::V3 {
        return false;
    }

    let validity = cert.validity();
    let not_before = validity.not_before.timestamp();
    let not_after = validity.not_after.timestamp();
    let Ok(now) = i64::try_from(now.as_secs()) else {
        return false;
    };
    let Some(validity_secs) = not_after.checked_sub(not_before) else {
        return false;
    };
    if now < not_before
        || now > not_after
        || !(0..=MAX_PINNED_CERT_VALIDITY_SECS).contains(&validity_secs)
    {
        return false;
    }

    let public_key_algorithm = &cert.public_key().algorithm;
    let is_p256 = public_key_algorithm.algorithm == OID_KEY_TYPE_EC_PUBLIC_KEY
        && public_key_algorithm
            .parameters
            .as_ref()
            .and_then(|parameters| parameters.as_oid().ok())
            .is_some_and(|curve| curve == OID_EC_P256);
    if !is_p256 {
        return false;
    }

    let outer_signature = &cert.signature_algorithm;
    let tbs_signature = &cert.tbs_certificate.signature;
    outer_signature.algorithm == OID_SIG_ECDSA_WITH_SHA256
        && outer_signature.parameters.is_none()
        && tbs_signature == outer_signature
}

/// Fuzzing entry point for the pin-policy check (the `cert_pin_policy` target
/// in `tools/fuzz`): same code path as `verify_server_cert`, with the
/// verification time taken as raw Unix seconds so the fuzz crate does not need
/// a rustls dependency. Not used by production callers.
pub fn certificate_satisfies_pin_policy_at(der: &[u8], now_unix_secs: u64) -> bool {
    certificate_satisfies_pin_policy(
        der,
        rustls::pki_types::UnixTime::since_unix_epoch(std::time::Duration::from_secs(
            now_unix_secs,
        )),
    )
}

/// Pin the server certificate by SHA-256(DER). Connection fails with a
/// certificate error unless the presented end-entity cert matches one of the
/// expected hashes.
#[derive(Debug)]
pub(crate) struct PinnedCertVerifier {
    hashes: Vec<[u8; 32]>,
}

impl PinnedCertVerifier {
    pub(crate) fn new(hashes: Vec<[u8; 32]>) -> Self {
        Self { hashes }
    }

    /// Parse a comma-separated list of base64 SHA-256 hashes (the same string
    /// `wt_generate_cert` / `wt_new_server` hand out as `hashBase64`).
    // Called from the wasm-only bridge and from tests; unused in the native
    // non-test lib build.
    #[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
    pub(crate) fn parse_hashes(csv: &str) -> Result<Vec<[u8; 32]>, String> {
        use base64::Engine as _;
        let mut out = Vec::new();
        for part in csv.split(',') {
            let part = part.trim();
            if part.is_empty() {
                continue;
            }
            let raw = base64::engine::general_purpose::STANDARD
                .decode(part)
                .map_err(|_| INVALID_CERT_HASH.to_string())?;
            let arr: [u8; 32] = raw.try_into().map_err(|_| INVALID_CERT_HASH.to_string())?;
            out.push(arr);
        }
        if out.is_empty() {
            return Err(INVALID_CERT_HASH.to_string());
        }
        Ok(out)
    }
}

impl rustls::client::danger::ServerCertVerifier for PinnedCertVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &rustls::pki_types::CertificateDer<'_>,
        _intermediates: &[rustls::pki_types::CertificateDer<'_>],
        _server_name: &rustls::pki_types::ServerName<'_>,
        _ocsp: &[u8],
        now: rustls::pki_types::UnixTime,
    ) -> Result<rustls::client::danger::ServerCertVerified, rustls::Error> {
        use sha2::{Digest, Sha256};
        let digest: [u8; 32] = Sha256::digest(end_entity.as_ref()).into();
        if !self.hashes.contains(&digest)
            || !certificate_satisfies_pin_policy(end_entity.as_ref(), now)
        {
            return Err(application_verification_failure());
        }
        Ok(rustls::client::danger::ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &rustls::pki_types::CertificateDer<'_>,
        dss: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        ensure_p256_signature_scheme(dss.scheme)?;
        rustls::crypto::verify_tls12_signature(
            message,
            cert,
            dss,
            &rustls::crypto::ring::default_provider().signature_verification_algorithms,
        )
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &rustls::pki_types::CertificateDer<'_>,
        dss: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        ensure_p256_signature_scheme(dss.scheme)?;
        rustls::crypto::verify_tls13_signature(
            message,
            cert,
            dss,
            &rustls::crypto::ring::default_provider().signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
        vec![rustls::SignatureScheme::ECDSA_NISTP256_SHA256]
    }
}

/// How a client decides whether to trust the server's certificate.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ClientTrust {
    /// Pin by SHA-256(DER) — the browser's `serverCertificateHashes` model and
    /// the default, since a wasm client has no system trust store to fall back on.
    Pinned(Vec<[u8; 32]>),
    /// Verify a normal certificate chain against caller-supplied CA roots.
    /// Nothing is trusted beyond these roots: there is no bundled root store.
    CaRoots(String),
}

impl ClientTrust {
    /// Read the trust model out of a client config object.
    ///
    /// Hash pinning stays the default; `caPem` opts into normal chain
    /// verification. Supplying both is an error rather than a silent
    /// preference, since that combination always means a misconfiguration.
    pub fn from_config(parsed: &serde_json::Value) -> Result<Self, String> {
        let field = |name: &str| {
            parsed
                .get(name)
                .and_then(|v| v.as_str())
                .filter(|s| !s.trim().is_empty())
        };
        match (field("certHashesBase64"), field("caPem")) {
            (Some(_), Some(_)) => Err(
                "E_INVALID_ARGUMENT: certHashesBase64 and caPem are mutually exclusive".to_string(),
            ),
            (None, None) => Err("E_TLS: certHashesBase64 missing".to_string()),
            (Some(csv), None) => Ok(Self::Pinned(PinnedCertVerifier::parse_hashes(csv)?)),
            (None, Some(pem)) => Ok(Self::CaRoots(pem.to_string())),
        }
    }
}

/// Build a TLS 1.3 / h3 client config for the given trust model.
pub fn client_crypto(trust: ClientTrust) -> Result<rustls::ClientConfig, String> {
    match trust {
        ClientTrust::Pinned(hashes) => client_crypto_pinned(hashes),
        ClientTrust::CaRoots(pem) => client_crypto_ca_roots(&pem),
    }
}

/// Build a TLS 1.3 / h3 client config that verifies the server chain against
/// `ca_pem`, a PEM bundle of trust anchors supplied by the caller.
///
/// Certificate lifetimes are checked against `UnixTime::now()`. On wasm32 that
/// resolves through `rustls-pki-types`' `web` feature to `web-time`, i.e. the
/// browser's `Date.now()` — no custom `TimeProvider` is required.
pub fn client_crypto_ca_roots(ca_pem: &str) -> Result<rustls::ClientConfig, String> {
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let verifier = ca_roots_verifier(ca_pem, provider.clone())?;
    let mut cfg = rustls::ClientConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13])
        .map_err(format_verify_error)?
        .with_webpki_verifier(verifier)
        .with_no_client_auth();
    cfg.alpn_protocols = vec![b"h3".to_vec()];
    Ok(cfg)
}

/// Build the webpki chain verifier for a PEM bundle of trust anchors.
fn ca_roots_verifier(
    ca_pem: &str,
    provider: Arc<rustls::crypto::CryptoProvider>,
) -> Result<Arc<rustls::client::WebPkiServerVerifier>, String> {
    let anchors = rustls_pemfile::certs(&mut ca_pem.as_bytes())
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| format!("E_TLS: caPem: {e}"))?;
    if anchors.is_empty() {
        return Err("E_TLS: no certificates in caPem".to_string());
    }
    let mut roots = rustls::RootCertStore::empty();
    for anchor in anchors {
        roots
            .add(anchor)
            .map_err(|e| format!("E_TLS: caPem: {e}"))?;
    }

    rustls::client::WebPkiServerVerifier::builder_with_provider(Arc::new(roots), provider)
        .build()
        .map_err(|e| format!("E_TLS: caPem: {e}"))
}

/// Build a TLS 1.3 / h3 client config that pins the server cert by hash.
///
/// Configs for the same pin set share `verifier` / client-auth resolver Arcs
/// (via a process-local cache) so rustls resumption `compatible_config` stays
/// true when tickets are hydrated into a fresh endpoint's ticket store.
pub(crate) fn client_crypto_pinned(hashes: Vec<[u8; 32]>) -> Result<rustls::ClientConfig, String> {
    use std::sync::{Mutex, OnceLock, PoisonError};

    static CACHE: OnceLock<Mutex<HashMap<Vec<[u8; 32]>, rustls::ClientConfig>>> = OnceLock::new();
    let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    let mut key = hashes;
    key.sort();
    {
        let guard = cache.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(cfg) = guard.get(&key) {
            return Ok(cfg.clone());
        }
    }
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let mut cfg = rustls::ClientConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13])
        .map_err(format_verify_error)?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(PinnedCertVerifier::new(key.clone())))
        .with_no_client_auth();
    cfg.alpn_protocols = vec![b"h3".to_vec()];
    let mut guard = cache.lock().unwrap_or_else(PoisonError::into_inner);
    Ok(guard.entry(key).or_insert(cfg).clone())
}

#[cfg(test)]
#[path = "verify_tests.rs"]
mod tests;
