//! W3C serverCertificateHashes pinned certificate verifier and the client trust model.

use sha2::{Digest, Sha256};
use std::sync::Arc;

#[derive(Debug)]
pub(super) struct PinnedCertVerifier {
    pub(super) pins: Vec<[u8; 32]>,
    pub(super) provider: Arc<rustls::crypto::CryptoProvider>,
}

pub(super) const MAX_PINNED_CERT_VALIDITY_SECS: i64 = 14 * 24 * 60 * 60;

impl rustls::client::danger::ServerCertVerifier for PinnedCertVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &rustls::pki_types::CertificateDer<'_>,
        _intermediates: &[rustls::pki_types::CertificateDer<'_>],
        _server_name: &rustls::pki_types::ServerName<'_>,
        _ocsp_response: &[u8],
        now: rustls::pki_types::UnixTime,
    ) -> std::result::Result<rustls::client::danger::ServerCertVerified, rustls::Error> {
        let mut hasher = Sha256::new();
        hasher.update(end_entity.as_ref());
        let actual: [u8; 32] = hasher.finalize().into();
        if !self.pins.iter().any(|p| p == &actual) {
            return Err(rustls::Error::General(
                "E_TLS: server certificate hash mismatch".to_string(),
            ));
        }
        // W3C custom-verification guardrails: currently valid, validity <= 14 days.
        let (_, cert) = x509_parser::parse_x509_certificate(end_entity.as_ref())
            .map_err(|_| rustls::Error::General("E_TLS: pinned certificate unparsable".into()))?;
        let now_secs = now.as_secs() as i64;
        let not_before = cert.validity().not_before.timestamp();
        let not_after = cert.validity().not_after.timestamp();
        if now_secs < not_before || now_secs > not_after {
            return Err(rustls::Error::General(
                "E_TLS: pinned certificate expired or not yet valid".to_string(),
            ));
        }
        if not_after - not_before > MAX_PINNED_CERT_VALIDITY_SECS {
            return Err(rustls::Error::General(
                "E_TLS: pinned certificate validity exceeds 14 days (W3C limit)".to_string(),
            ));
        }
        // W3C serverCertificateHashes requires the certificate use ECDSA over
        // NIST P-256. Enforce id-ecPublicKey (1.2.840.10045.2.1) with the
        // secp256r1/prime256v1 curve (1.2.840.10045.3.1.7); otherwise a
        // Chromium client would reject a cert our pin path would accept.
        let spki = &cert.public_key().algorithm;
        let is_ec = spki.algorithm.to_id_string() == "1.2.840.10045.2.1";
        let is_p256 = spki
            .parameters
            .as_ref()
            .and_then(|p| p.as_oid().ok())
            .map(|oid| oid.to_id_string() == "1.2.840.10045.3.1.7")
            .unwrap_or(false);
        if !is_ec || !is_p256 {
            return Err(rustls::Error::General(
                "E_TLS: pinned certificate must use ECDSA P-256 (W3C serverCertificateHashes)"
                    .to_string(),
            ));
        }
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
            &self.provider.signature_verification_algorithms,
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
            &self.provider.signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
        self.provider
            .signature_verification_algorithms
            .supported_schemes()
    }
}

/// How a client decides to trust a server. Connect and the 0-RTT vault use the
/// same value, so the identity a connect stores tickets under is the one export
/// and import look up.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ClientTrust {
    /// The platform roots.
    Platform,
    /// `tls.insecureSkipVerify`: any certificate (development only).
    Insecure,
    /// `tls.caPem`: the platform roots plus these.
    CaRoots(String),
    /// `serverCertificateHashes`: exactly these SHA-256 digests.
    Pinned(Vec<[u8; 32]>),
}

impl ClientTrust {
    pub(crate) fn insecure_skip_verify(&self) -> bool {
        matches!(self, Self::Insecure)
    }

    pub(crate) fn ca_pem(&self) -> Option<&str> {
        match self {
            Self::CaRoots(pem) => Some(pem),
            _ => None,
        }
    }

    pub(crate) fn pinned_hashes(&self) -> &[[u8; 32]] {
        match self {
            Self::Pinned(pins) => pins,
            _ => &[],
        }
    }
}
