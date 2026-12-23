//! Server TLS rotation, handshake deadline and close-drain helpers (NAPI-free).
//! Bind/retry live in `server_spawn.rs` (outside coverage floors).
//! NAPI bindings live in `server_napi.rs`. Coverage floors target this module.

use crate::error::{WtError, WtResult};
use std::future::IntoFuture;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;
use tokio::sync::watch;

use crate::server_metrics::ServerMetrics;
use crate::server_tls::TlsRefusal;

pub struct ServerRuntimeState {
    /// Taken by `close()`: a server without it is closed.
    pub shutdown_tx: Option<watch::Sender<()>>,
    pub tls_resolver: Arc<crate::server_tls::LiveServerCertResolver>,
    pub explicit_default_cert: bool,
}

pub(crate) fn ensure_explicit_default_cert(state: &ServerRuntimeState) -> WtResult<()> {
    if state.explicit_default_cert {
        return Ok(());
    }
    Err(WtError::exact(
        "E_INVALID_ARGUMENT: tls rotation failed: SNI management requires a non-empty default certPem/keyPem",
    ))
}

pub fn ensure_server_open(state: &ServerRuntimeState) -> WtResult<()> {
    if state.shutdown_tx.is_none() {
        return Err(WtError::exact("E_SESSION_CLOSED: server is closed"));
    }
    Ok(())
}

/// A TLS rotation refused with the code its cause maps to. Bad certificate or
/// key material is `E_TLS`, as it is for `createServer`; a malformed request
/// (bad JSON, name or policy) is `E_INVALID_ARGUMENT`.
pub fn map_tls_rotation_error(refusal: TlsRefusal) -> WtError {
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

mod close;
mod drain;
mod instance;
mod start;
mod tls_rotation;

pub use drain::CloseDrainTiming;
pub use drain::SOCKET_HELD_LOG;
#[cfg(test)]
pub(crate) use drain::{ENDPOINT_LINGER, server_runtime_is_idle};
pub(crate) use drain::{HandshakeDeadline, HandshakeTimedOut, wait_for_server_drain};
pub use instance::Server;
pub use start::ServerEvents;
pub use tls_rotation::remove_sni_cert_state;
pub use tls_rotation::replace_sni_certs_state;
pub use tls_rotation::rotate_default_cert;
pub use tls_rotation::rotate_tls_config;
pub use tls_rotation::set_unknown_sni_policy_state;
pub use tls_rotation::tls_snapshot_from_state;
pub use tls_rotation::upsert_sni_cert_state;

#[cfg(test)]
#[path = "server_tests.rs"]
mod tests;
