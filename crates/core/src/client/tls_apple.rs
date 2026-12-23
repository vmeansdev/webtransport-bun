//! Trust on iOS, whose authorities no program can list: the system itself has
//! to judge a certificate chain.

use super::tls::build_client_tls_config;
use rustls::pki_types::{CertificateDer, pem::PemObject};
use std::sync::Arc;

/// A config for which the system judges, with the authorities in `ca_pem`
/// next to its own.
pub(super) fn trusting_the_system(ca_pem: Option<&str>) -> Result<rustls::ClientConfig, String> {
    let extra = CertificateDer::pem_slice_iter(ca_pem.unwrap_or_default().as_bytes())
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| format!("E_TLS: invalid CA PEM: {e}"))?;
    if ca_pem.is_some() && extra.is_empty() {
        return Err("E_TLS: no valid CA certificate found in caPem".to_owned());
    }
    let nobody = Arc::new(rustls::RootCertStore::empty());
    let mut config = build_client_tls_config(nobody, false, &[])?;
    let provider = Arc::clone(config.crypto_provider());
    let verifier = rustls_platform_verifier::Verifier::new_with_extra_roots(extra, provider)
        .map_err(|e| format!("E_TLS: the system's trust is not available: {e}"))?;
    config
        .dangerous()
        .set_certificate_verifier(Arc::new(verifier));
    Ok(config)
}
