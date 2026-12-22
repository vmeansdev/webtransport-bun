//! Server TLS rotation, handshake deadline and close-drain helpers (NAPI-free).
//! Bind/retry live in `server_spawn.rs` (outside coverage floors).
//! NAPI bindings live in `server_napi.rs`. Coverage floors target this module.

use crate::error::{WtError, WtResult};
use serde::Deserialize;
use std::future::IntoFuture;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;
use tokio::sync::watch;

use crate::server_metrics::ServerMetrics;
use crate::server_tls::TlsRefusal;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ServerTlsSniEntry {
    server_name: String,
    cert_pem: String,
    key_pem: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ServerTlsConfigInput {
    cert_pem: String,
    key_pem: String,
    #[serde(default)]
    ca_pem: String,
    #[serde(default)]
    sni: Vec<ServerTlsSniEntry>,
    #[serde(default)]
    unknown_sni_policy: Option<String>,
    /// Serve a generated self-signed certificate (development only).
    #[serde(default)]
    self_signed: bool,
}

/// The partial update `server.updateTls()` takes; every field is optional.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct ServerTlsPatchInput {
    cert_pem: Option<String>,
    key_pem: Option<String>,
    ca_pem: Option<String>,
    sni: Option<Vec<ServerTlsSniEntry>>,
    sni_upsert: Option<Vec<ServerTlsSniEntry>>,
    sni_remove: Option<Vec<String>>,
    unknown_sni_policy: Option<String>,
}

impl From<ServerTlsSniEntry> for crate::server_tls::SniCertConfig {
    fn from(entry: ServerTlsSniEntry) -> Self {
        Self {
            server_name: entry.server_name,
            cert_pem: entry.cert_pem,
            key_pem: entry.key_pem,
        }
    }
}

pub(crate) fn parse_unknown_sni_policy(
    value: Option<&str>,
) -> std::result::Result<crate::server_tls::UnknownSniPolicy, TlsRefusal> {
    match value.unwrap_or("reject") {
        "reject" => Ok(crate::server_tls::UnknownSniPolicy::Reject),
        "default" => Ok(crate::server_tls::UnknownSniPolicy::Default),
        other => Err(TlsRefusal::invalid_argument(format!(
            "unknownSniPolicy must be \"reject\" or \"default\", got \"{}\"",
            other
        ))),
    }
}

pub(crate) fn parse_tls_resolver_config(
    tls_config_json: &str,
) -> std::result::Result<crate::server_tls::ResolverConfig, TlsRefusal> {
    let input: ServerTlsConfigInput = serde_json::from_str(tls_config_json)
        .map_err(|e| TlsRefusal::invalid_argument(format!("invalid server tls JSON: {}", e)))?;
    if !input.ca_pem.trim().is_empty() {
        return Err(TlsRefusal::unsupported_argument(
            "server tls.caPem is not supported yet",
        ));
    }
    if (input.cert_pem.trim().is_empty() || input.key_pem.trim().is_empty())
        && (!input.sni.is_empty() || input.unknown_sni_policy.is_some())
    {
        return Err(TlsRefusal::invalid_argument(
            "server tls.sni and unknownSniPolicy require non-empty default certPem/keyPem",
        ));
    }
    if input.cert_pem.trim().is_empty() != input.key_pem.trim().is_empty() {
        return Err(TlsRefusal::invalid_argument(
            "tls.certPem and tls.keyPem must both be set or both omitted",
        ));
    }
    match (input.cert_pem.trim().is_empty(), input.self_signed) {
        (true, false) => {
            return Err(TlsRefusal::material(
                "empty tls.certPem and tls.keyPem need tls.selfSigned: true",
            ));
        }
        (false, true) => {
            return Err(TlsRefusal::invalid_argument(
                "tls.selfSigned cannot be combined with tls.certPem and tls.keyPem",
            ));
        }
        _ => {}
    }
    Ok(crate::server_tls::ResolverConfig {
        default_cert_pem: input.cert_pem,
        default_key_pem: input.key_pem,
        sni_certs: input
            .sni
            .into_iter()
            .map(|entry| crate::server_tls::SniCertConfig {
                server_name: entry.server_name,
                cert_pem: entry.cert_pem,
                key_pem: entry.key_pem,
            })
            .collect(),
        unknown_sni_policy: parse_unknown_sni_policy(input.unknown_sni_policy.as_deref())?,
    })
}

pub(crate) fn parse_sni_entries_json(
    sni_json: &str,
) -> std::result::Result<Vec<crate::server_tls::SniCertConfig>, TlsRefusal> {
    let entries: Vec<ServerTlsSniEntry> = serde_json::from_str(sni_json)
        .map_err(|e| TlsRefusal::invalid_argument(format!("invalid server SNI JSON: {}", e)))?;
    Ok(entries
        .into_iter()
        .map(|entry| crate::server_tls::SniCertConfig {
            server_name: entry.server_name,
            cert_pem: entry.cert_pem,
            key_pem: entry.key_pem,
        })
        .collect())
}

pub(crate) struct ServerRuntimeState {
    /// Taken by `close()`: a server without it is closed.
    pub(crate) shutdown_tx: Option<watch::Sender<()>>,
    pub(crate) tls_resolver: Arc<crate::server_tls::LiveServerCertResolver>,
    pub(crate) explicit_default_cert: bool,
}

pub(crate) fn ensure_explicit_default_cert(state: &ServerRuntimeState) -> WtResult<()> {
    if state.explicit_default_cert {
        return Ok(());
    }
    Err(WtError::exact(
        "E_INVALID_ARGUMENT: tls rotation failed: SNI management requires a non-empty default certPem/keyPem",
    ))
}

pub(crate) fn ensure_server_open(state: &ServerRuntimeState) -> WtResult<()> {
    if state.shutdown_tx.is_none() {
        return Err(WtError::exact("E_SESSION_CLOSED: server is closed"));
    }
    Ok(())
}

/// A TLS rotation refused with the code its cause maps to. Bad certificate or
/// key material is `E_TLS`, as it is for `createServer`; a malformed request
/// (bad JSON, name or policy) is `E_INVALID_ARGUMENT`.
pub(crate) fn map_tls_rotation_error(refusal: TlsRefusal) -> WtError {
    WtError::exact(format!(
        "{}: tls rotation failed: {}",
        refusal.code, refusal.detail
    ))
}

pub(crate) fn map_tls_material_rotation_error(detail: impl std::fmt::Display) -> WtError {
    map_tls_rotation_error(TlsRefusal::material(detail.to_string()))
}

pub(crate) fn map_certificate_rotation_error(detail: impl std::fmt::Display) -> WtError {
    WtError::exact(format!("E_TLS: certificate rotation failed: {}", detail))
}

pub(super) fn normalize_name_for_rotation(
    server_name: &str,
) -> WtResult<crate::server_tls::SniName> {
    crate::server_tls::normalize_server_name(server_name)
        .map_err(|detail| map_tls_rotation_error(TlsRefusal::invalid_argument(detail)))
}

/// Normalizes each SNI entry's name and parses its material. A bad name or a
/// duplicate is a malformed request (`E_INVALID_ARGUMENT`); bad certificate or
/// key material is `E_TLS`, as it is for `createServer`.
pub(super) fn build_sni_certs(
    sni_certs: &[crate::server_tls::SniCertConfig],
) -> WtResult<std::collections::HashMap<crate::server_tls::SniName, Arc<rustls::sign::CertifiedKey>>>
{
    if sni_certs.len() > crate::server_tls::MAX_SNI_ENTRIES {
        return Err(map_tls_rotation_error(crate::server_tls::sni_cap_refusal()));
    }
    let mut certs_by_name = std::collections::HashMap::new();
    let mut original_names_by_normalized = std::collections::HashMap::new();
    for sni_cert in sni_certs {
        let server_name = normalize_name_for_rotation(&sni_cert.server_name)?;
        if let Some(existing_original) = original_names_by_normalized.get(&server_name) {
            return Err(map_tls_rotation_error(TlsRefusal::invalid_argument(
                format!(
                    "duplicate serverName entry after normalization: \"{}\" conflicts with \"{}\" as \"{}\"",
                    sni_cert.server_name, existing_original, server_name
                ),
            )));
        }
        let certified_key =
            crate::server_tls::parse_certified_key(&sni_cert.cert_pem, &sni_cert.key_pem)
                .map_err(map_tls_material_rotation_error)?;
        original_names_by_normalized.insert(server_name.clone(), sni_cert.server_name.clone());
        certs_by_name.insert(server_name, certified_key);
    }
    Ok(certs_by_name)
}

mod drain;
mod tls_rotation;

pub(crate) use drain::{
    CloseDrainTiming, HandshakeDeadline, HandshakeTimedOut, wait_for_server_drain,
};
#[cfg(test)]
pub(crate) use drain::{ENDPOINT_LINGER, SOCKET_HELD_LOG, server_runtime_is_idle};
pub(crate) use tls_rotation::{
    remove_sni_cert_state, replace_sni_certs_state, rotate_default_cert, rotate_tls_config,
    set_unknown_sni_policy_state, tls_snapshot_from_state, upsert_sni_cert_state,
};

#[cfg(test)]
#[path = "server_tests.rs"]
mod tests;
