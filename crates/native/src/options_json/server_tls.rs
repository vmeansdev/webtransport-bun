//! The TLS objects a server is created and updated with.

use crate::server_tls::{ResolverConfig, SniCertConfig, TlsRefusal, TlsUpdate, UnknownSniPolicy};
use serde::Deserialize;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SniEntry {
    server_name: String,
    cert_pem: String,
    key_pem: String,
}

impl From<SniEntry> for SniCertConfig {
    fn from(entry: SniEntry) -> Self {
        Self {
            server_name: entry.server_name,
            cert_pem: entry.cert_pem,
            key_pem: entry.key_pem,
        }
    }
}

fn sni_certs(entries: Vec<SniEntry>) -> Vec<SniCertConfig> {
    entries.into_iter().map(SniCertConfig::from).collect()
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct TlsInput {
    cert_pem: String,
    key_pem: String,
    #[serde(default)]
    ca_pem: String,
    #[serde(default)]
    sni: Vec<SniEntry>,
    unknown_sni_policy: Option<String>,
    #[serde(default)]
    self_signed: bool,
}

/// The partial update `server.updateTls()` takes; every field is optional.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct TlsPatchInput {
    cert_pem: Option<String>,
    key_pem: Option<String>,
    ca_pem: Option<String>,
    sni: Option<Vec<SniEntry>>,
    sni_upsert: Option<Vec<SniEntry>>,
    sni_remove: Option<Vec<String>>,
    unknown_sni_policy: Option<String>,
}

fn malformed(what: &str, error: serde_json::Error) -> TlsRefusal {
    TlsRefusal::invalid_argument(format!("invalid server {what} JSON: {error}"))
}

fn refuse_ca_pem(ca_pem: &str) -> Result<(), TlsRefusal> {
    if ca_pem.trim().is_empty() {
        return Ok(());
    }
    Err(TlsRefusal::unsupported_argument(
        "server tls.caPem is not supported yet",
    ))
}

pub(super) fn tls_from_json(json: &str) -> Result<ResolverConfig, TlsRefusal> {
    let input: TlsInput = serde_json::from_str(json).map_err(|e| malformed("tls", e))?;
    refuse_ca_pem(&input.ca_pem)?;
    Ok(ResolverConfig {
        default_cert_pem: input.cert_pem,
        default_key_pem: input.key_pem,
        self_signed: input.self_signed,
        sni_certs: sni_certs(input.sni),
        unknown_sni_policy: input
            .unknown_sni_policy
            .as_deref()
            .map(unknown_sni_policy)
            .transpose()?,
    })
}

pub(crate) fn tls_update_from_json(json: &str) -> Result<TlsUpdate, TlsRefusal> {
    let input: TlsPatchInput = serde_json::from_str(json).map_err(|e| malformed("tls", e))?;
    refuse_ca_pem(input.ca_pem.as_deref().unwrap_or_default())?;
    Ok(TlsUpdate {
        cert_pem: input.cert_pem,
        key_pem: input.key_pem,
        sni: input.sni.map(sni_certs),
        sni_upsert: input.sni_upsert.map(sni_certs),
        sni_remove: input.sni_remove,
        unknown_sni_policy: input
            .unknown_sni_policy
            .as_deref()
            .map(unknown_sni_policy)
            .transpose()?,
    })
}

pub(crate) fn sni_certs_from_json(json: &str) -> Result<Vec<SniCertConfig>, TlsRefusal> {
    serde_json::from_str(json)
        .map(sni_certs)
        .map_err(|e| malformed("SNI", e))
}

pub(crate) fn unknown_sni_policy(name: &str) -> Result<UnknownSniPolicy, TlsRefusal> {
    match name {
        "reject" => Ok(UnknownSniPolicy::Reject),
        "default" => Ok(UnknownSniPolicy::Default),
        other => Err(TlsRefusal::invalid_argument(format!(
            "unknownSniPolicy must be \"reject\" or \"default\", got \"{other}\""
        ))),
    }
}

#[cfg(test)]
#[path = "server_tls_tests.rs"]
mod tests;
