//! W3C serverCertificateHashes pinned certificate verifier and hash parsing.

use crate::error::{WtCode, WtError};
use crate::options_json::{array_field, bool_field, object_field, string_field};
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

/// The one trust model a client options object selects from
/// `tls.insecureSkipVerify`, a non-empty `tls.caPem` and
/// `serverCertificateHashes`. Connect and the 0-RTT vault both read it here,
/// so the identity a connect stores tickets under is the one export and
/// import look up.
#[derive(Debug, PartialEq, Eq)]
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

/// Two trust inputs together are a malformed request, refused in the
/// facade's order and words: honouring one would silently drop the other
/// (skipping verification drops a CA or a pin, a CA chain drops a pin).
pub(crate) fn parse_client_trust(opts: &serde_json::Value) -> Result<ClientTrust, WtError> {
    let exclusive = |pair: &str| {
        WtError::new(
            WtCode::EInvalidArgument,
            format!("{pair} are mutually exclusive"),
        )
    };
    let (insecure_skip_verify, ca_pem) = match object_field(opts, "tls")? {
        Some(tls) => (
            bool_field(tls, "tls.insecureSkipVerify")?,
            string_field(tls, "tls.caPem")?
                .filter(|s| !s.is_empty())
                .map(String::from),
        ),
        None => (false, None),
    };
    if insecure_skip_verify && ca_pem.is_some() {
        return Err(exclusive("tls.caPem and tls.insecureSkipVerify"));
    }
    let pinned_hashes = parse_server_certificate_hashes(opts)?;
    match (insecure_skip_verify, ca_pem, pinned_hashes.is_empty()) {
        (_, Some(_), false) => Err(exclusive("serverCertificateHashes and tls.caPem")),
        (true, _, false) => Err(exclusive(
            "serverCertificateHashes and tls.insecureSkipVerify",
        )),
        (false, None, false) => Ok(ClientTrust::Pinned(pinned_hashes)),
        (true, _, true) => Ok(ClientTrust::Insecure),
        (false, Some(pem), true) => Ok(ClientTrust::CaRoots(pem)),
        (false, None, true) => Ok(ClientTrust::Platform),
    }
}

/// An algorithm other than SHA-256 is one the client cannot pin with
/// (`E_UNSUPPORTED_ARGUMENT`); an entry of the wrong shape or length is
/// malformed (`E_INVALID_ARGUMENT`). The codes and the order of the checks
/// match the facade's validator; the messages name the JSON byte array the
/// addon receives instead of the facade's BufferSource.
fn parse_server_certificate_hashes(opts: &serde_json::Value) -> Result<Vec<[u8; 32]>, WtError> {
    let malformed = |detail: &str| {
        WtError::new(
            WtCode::EInvalidArgument,
            format!("serverCertificateHashes {detail}"),
        )
    };
    let mut out = Vec::new();
    for entry in array_field(opts, "serverCertificateHashes")? {
        let algorithm = entry
            .get("algorithm")
            .and_then(|v| v.as_str())
            .unwrap_or_default();
        if algorithm != "sha-256" {
            return Err(WtError::new(
                WtCode::EUnsupportedArgument,
                format!(
                    "serverCertificateHashes only supports algorithm \"sha-256\", got \"{algorithm}\""
                ),
            ));
        }
        let value = entry
            .get("value")
            .and_then(|v| v.as_array())
            .ok_or_else(|| malformed("entry value must be a byte-array"))?;
        if value.len() != 32 {
            return Err(malformed("value must be 32-byte SHA-256"));
        }
        let mut pin = [0u8; 32];
        for (i, entry) in value.iter().enumerate() {
            pin[i] = entry
                .as_u64()
                .and_then(|v| u8::try_from(v).ok())
                .ok_or_else(|| malformed("entry value must be a byte-array"))?;
        }
        out.push(pin);
    }
    Ok(out)
}
