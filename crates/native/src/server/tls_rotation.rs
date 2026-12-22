//! Server TLS live rotation and snapshot operations.

use super::*;
use crate::server_tls::{SniCertConfig, TlsUpdate, UnknownSniPolicy};

pub(crate) fn rotate_default_cert(
    state: &mut ServerRuntimeState,
    cert_pem: &str,
    key_pem: &str,
) -> WtResult<()> {
    ensure_server_open(state)?;
    if cert_pem.trim().is_empty() != key_pem.trim().is_empty() {
        return Err(WtError::exact(
            "E_INVALID_ARGUMENT: certificate rotation failed: certPem and keyPem must both be set",
        ));
    }
    let certified_key = crate::server_tls::parse_certified_key(cert_pem, key_pem)
        .map_err(map_certificate_rotation_error)?;
    state.tls_resolver.replace_default(certified_key);
    state.explicit_default_cert = true;
    Ok(())
}

/// Applies a partial TLS update, the same patch the WASM server takes: an
/// omitted field keeps its current value, `sni` replaces the whole map (`[]`
/// clears it), then `sniRemove` and `sniUpsert` edit the result. Everything is
/// validated before the resolver is touched, and the resolver applies the
/// patch under one write lock, so a refusal changes nothing.
pub(crate) fn rotate_tls_config(state: &mut ServerRuntimeState, input: TlsUpdate) -> WtResult<()> {
    ensure_server_open(state)?;
    let default_cert = match (input.cert_pem.as_deref(), input.key_pem.as_deref()) {
        (Some(cert), Some(key)) if cert.trim().is_empty() == key.trim().is_empty() => Some(
            crate::server_tls::parse_certified_key(cert, key)
                .map_err(map_tls_material_rotation_error)?,
        ),
        (None, None) => None,
        _ => {
            return Err(map_tls_rotation_error(TlsRefusal::invalid_argument(
                "tls.certPem and tls.keyPem must both be set or both omitted",
            )));
        }
    };
    let touches_sni = input.sni.is_some()
        || input.sni_upsert.is_some()
        || input.sni_remove.is_some()
        || input.unknown_sni_policy.is_some();
    if touches_sni && default_cert.is_none() {
        ensure_explicit_default_cert(state)?;
    }
    let replace_sni = input.sni.as_deref().map(build_sni_certs).transpose()?;
    let upsert_sni = build_sni_certs(input.sni_upsert.as_deref().unwrap_or_default())?;
    let remove_sni = input
        .sni_remove
        .unwrap_or_default()
        .iter()
        .map(|name| normalize_name_for_rotation(name))
        .collect::<WtResult<Vec<_>>>()?;
    let rotates_default = default_cert.is_some();
    state
        .tls_resolver
        .apply_patch(crate::server_tls::ResolverPatch {
            default_cert,
            unknown_sni_policy: input.unknown_sni_policy,
            replace_sni,
            remove_sni,
            upsert_sni,
        })
        .map_err(map_tls_rotation_error)?;
    if rotates_default {
        state.explicit_default_cert = true;
    }
    Ok(())
}

pub(crate) fn replace_sni_certs_state(
    state: &ServerRuntimeState,
    sni_certs: &[SniCertConfig],
) -> WtResult<()> {
    ensure_server_open(state)?;
    ensure_explicit_default_cert(state)?;
    let certs_by_name = build_sni_certs(sni_certs)?;
    state.tls_resolver.replace_sni_certs(certs_by_name);
    Ok(())
}

pub(crate) fn upsert_sni_cert_state(
    state: &ServerRuntimeState,
    server_name: &str,
    cert_pem: &str,
    key_pem: &str,
) -> WtResult<()> {
    ensure_server_open(state)?;
    ensure_explicit_default_cert(state)?;
    // The name is checked before the certificate, so a request bad in both
    // reports the name.
    let name = normalize_name_for_rotation(server_name)?;
    let certified_key = crate::server_tls::parse_certified_key(cert_pem, key_pem)
        .map_err(map_tls_material_rotation_error)?;
    state
        .tls_resolver
        .upsert_sni_cert(name, certified_key)
        .map_err(map_tls_rotation_error)?;
    Ok(())
}

pub(crate) fn remove_sni_cert_state(state: &ServerRuntimeState, server_name: &str) -> WtResult<()> {
    ensure_server_open(state)?;
    ensure_explicit_default_cert(state)?;
    let normalized = normalize_name_for_rotation(server_name)?;
    if !state.tls_resolver.remove_sni_cert(&normalized) {
        return Err(map_tls_rotation_error(TlsRefusal::invalid_argument(
            format!("unknown serverName entry: {}", normalized),
        )));
    }
    Ok(())
}

pub(crate) fn set_unknown_sni_policy_state(
    state: &ServerRuntimeState,
    policy: UnknownSniPolicy,
) -> WtResult<()> {
    ensure_server_open(state)?;
    ensure_explicit_default_cert(state)?;
    state.tls_resolver.set_unknown_sni_policy(policy);
    Ok(())
}

pub(crate) fn tls_snapshot_from_state(
    state: &ServerRuntimeState,
) -> WtResult<crate::metrics::ServerTlsSnapshot> {
    let snapshot = state.tls_resolver.tls_snapshot();
    Ok(crate::metrics::ServerTlsSnapshot {
        sni_server_names: snapshot.sni_server_names,
        unknown_sni_policy: match snapshot.unknown_sni_policy {
            crate::server_tls::UnknownSniPolicy::Reject => "reject".to_string(),
            crate::server_tls::UnknownSniPolicy::Default => "default".to_string(),
        },
    })
}
