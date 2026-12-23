//! Client TLS root store, rustls ClientConfig construction, and insecure verifier.

use super::tls_pinning::PinnedCertVerifier;

pub(super) type Roots = Vec<rustls::pki_types::CertificateDer<'static>>;

static PLATFORM_ROOTS: std::sync::OnceLock<Roots> = std::sync::OnceLock::new();

// Exception (A5): rustls-native-certs reads SSL_CERT_FILE and SSL_CERT_DIR
// here, on the blocking pool, so the read can race a JavaScript `setenv`.
// Reading them on the JavaScript thread first would not help: with neither
// set, the Linux platform loader (`openssl_probe::probe()`) reads the same
// variables itself, so no env-free path exists for the default case.
// Expires when openssl-probe or rustls-native-certs offers env-free platform
// probing, or the addon stops supporting `SSL_CERT_*` overrides.
fn load_platform_roots() -> Roots {
    rustls_native_certs::load_native_certs().certs
}

pub(super) fn platform_root_certs() -> &'static [rustls::pki_types::CertificateDer<'static>] {
    PLATFORM_ROOTS.get_or_init(load_platform_roots)
}

/// Reads and parses the OS trust store before a secure connect builds its TLS
/// config. The first read walks the whole store (half a second on a macOS
/// Keychain) and the parse checks every root; done inside the build either
/// would stall the client runtime's one worker, and with it every other
/// session's timers, while holding the pool or 0-RTT cache lock. Insecure
/// connects never use the store.
pub(super) async fn preload_platform_roots(insecure_skip_verify: bool) -> std::io::Result<()> {
    if insecure_skip_verify {
        return Ok(());
    }
    preload_roots(&PLATFORM_STORE, parse_platform_root_store).await
}

pub(super) async fn preload_roots<T: Send + Sync + 'static>(
    cell: &'static std::sync::OnceLock<T>,
    load: fn() -> T,
) -> std::io::Result<()> {
    if cell.get().is_some() {
        return Ok(());
    }
    tokio::task::spawn_blocking(move || {
        cell.get_or_init(load);
    })
    .await
    .map_err(|error| {
        std::io::Error::other(format!(
            "E_INTERNAL: reading the platform root certificates failed: {error}"
        ))
    })
}

static PLATFORM_STORE: std::sync::OnceLock<std::sync::Arc<rustls::RootCertStore>> =
    std::sync::OnceLock::new();

#[cfg(test)]
pub(super) fn platform_root_store_parsed() -> bool {
    PLATFORM_STORE.get().is_some()
}

/// The platform roots parsed into a store once; certificates rustls refuses
/// are skipped, as before.
fn platform_root_store() -> &'static std::sync::Arc<rustls::RootCertStore> {
    PLATFORM_STORE.get_or_init(parse_platform_root_store)
}

fn parse_platform_root_store() -> std::sync::Arc<rustls::RootCertStore> {
    let mut store = rustls::RootCertStore::empty();
    store.add_parsable_certificates(platform_root_certs().iter().cloned());
    std::sync::Arc::new(store)
}

/// The platform roots, plus the certificates in `ca_pem` when given. Without
/// one every connect shares the same parsed store.
pub(super) fn build_root_cert_store(
    ca_pem: Option<&str>,
) -> std::result::Result<std::sync::Arc<rustls::RootCertStore>, String> {
    use rustls::pki_types::pem::PemObject;

    let Some(pem) = ca_pem else {
        return Ok(std::sync::Arc::clone(platform_root_store()));
    };
    let mut root_store = rustls::RootCertStore::clone(platform_root_store());
    {
        let mut parsed = 0u32;
        let mut added = 0u32;
        for item in rustls::pki_types::CertificateDer::pem_slice_iter(pem.as_bytes()) {
            match item {
                Ok(der) => {
                    parsed += 1;
                    if root_store.add(der).is_ok() {
                        added += 1;
                    }
                }
                Err(e) => return Err(format!("E_TLS: invalid CA PEM: {}", e)),
            }
        }
        if added == 0 {
            if parsed == 0 {
                return Err("E_TLS: no valid CA certificate found in caPem".to_string());
            }
            return Err("E_TLS: CA PEM parsed but no certificates were accepted".to_string());
        }
    }

    Ok(std::sync::Arc::new(root_store))
}

/// Build a rustls ClientConfig for WebTransport with the given root store.
pub(super) fn build_client_tls_config(
    root_store: std::sync::Arc<rustls::RootCertStore>,
    insecure_skip_verify: bool,
    pinned_hashes: &[[u8; 32]],
) -> std::result::Result<rustls::ClientConfig, String> {
    use std::sync::Arc;

    let provider = Arc::new(rustls::crypto::ring::default_provider());

    let mut config = rustls::ClientConfig::builder_with_provider(Arc::clone(&provider))
        .with_protocol_versions(&[&rustls::version::TLS13])
        .map_err(|e| format!("E_TLS: failed to configure TLS versions: {}", e))?
        .with_root_certificates(Arc::clone(&root_store))
        .with_no_client_auth();

    if insecure_skip_verify {
        config
            .dangerous()
            .set_certificate_verifier(Arc::new(InsecureVerifier));
    } else if !pinned_hashes.is_empty() {
        config
            .dangerous()
            .set_certificate_verifier(Arc::new(PinnedCertVerifier {
                pins: pinned_hashes.to_vec(),
                provider,
            }));
    }

    config.alpn_protocols = vec![wtransport::proto::WEBTRANSPORT_ALPN.to_vec()];
    Ok(config)
}

/// Insecure verifier for dev-only insecureSkipVerify.
#[derive(Debug)]
pub(super) struct InsecureVerifier;

impl rustls::client::danger::ServerCertVerifier for InsecureVerifier {
    fn verify_server_cert(
        &self,
        _end_entity: &rustls::pki_types::CertificateDer<'_>,
        _intermediates: &[rustls::pki_types::CertificateDer<'_>],
        _server_name: &rustls::pki_types::ServerName<'_>,
        _ocsp_response: &[u8],
        _now: rustls::pki_types::UnixTime,
    ) -> std::result::Result<rustls::client::danger::ServerCertVerified, rustls::Error> {
        Ok(rustls::client::danger::ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &rustls::pki_types::CertificateDer<'_>,
        dss: &rustls::DigitallySignedStruct,
    ) -> std::result::Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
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
    ) -> std::result::Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(
            message,
            cert,
            dss,
            &rustls::crypto::ring::default_provider().signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
        rustls::crypto::ring::default_provider()
            .signature_verification_algorithms
            .supported_schemes()
    }
}
