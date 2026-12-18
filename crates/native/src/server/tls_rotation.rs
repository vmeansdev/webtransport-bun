//! Server TLS live rotation and snapshot operations.

use super::*;

pub(crate) fn rotate_default_cert(
    state: &mut ServerRuntimeState,
    cert_pem: &str,
    key_pem: &str,
) -> Result<()> {
    ensure_server_open(state)?;
    if cert_pem.trim().is_empty() != key_pem.trim().is_empty() {
        return Err(napi::Error::from_reason(
            "E_INVALID_ARGUMENT: certificate rotation failed: certPem and keyPem must both be set",
        ));
    }
    let certified_key = crate::server_tls::parse_certified_key(cert_pem, key_pem)
        .map_err(map_certificate_rotation_error)?;
    state
        .tls_resolver
        .replace_default(certified_key)
        .map_err(map_internal_error)?;
    state.explicit_default_cert = true;
    Ok(())
}

/// Applies a partial TLS update, the same patch the WASM server takes: an
/// omitted field keeps its current value, `sni` replaces the whole map (`[]`
/// clears it), then `sniRemove` and `sniUpsert` edit the result. Everything is
/// validated before the resolver is touched, and the resolver applies the
/// patch under one write lock, so a refusal changes nothing.
pub(crate) fn rotate_tls_config(
    state: &mut ServerRuntimeState,
    tls_patch_json: &str,
) -> Result<()> {
    ensure_server_open(state)?;
    let input: ServerTlsPatchInput = serde_json::from_str(tls_patch_json).map_err(|e| {
        map_tls_rotation_error(TlsRefusal::invalid_argument(format!(
            "invalid server tls JSON: {}",
            e
        )))
    })?;
    if input
        .ca_pem
        .as_deref()
        .is_some_and(|ca| !ca.trim().is_empty())
    {
        return Err(map_tls_rotation_error(TlsRefusal::unsupported_argument(
            "server tls.caPem is not supported yet",
        )));
    }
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
    let unknown_sni_policy = input
        .unknown_sni_policy
        .as_deref()
        .map(|policy| parse_unknown_sni_policy(Some(policy)))
        .transpose()
        .map_err(map_tls_rotation_error)?;
    let replace_sni = input
        .sni
        .map(|entries| build_sni_certs(&entries.into_iter().map(Into::into).collect::<Vec<_>>()))
        .transpose()?;
    let upsert_sni = build_sni_certs(
        &input
            .sni_upsert
            .unwrap_or_default()
            .into_iter()
            .map(Into::into)
            .collect::<Vec<_>>(),
    )?;
    let remove_sni = input
        .sni_remove
        .unwrap_or_default()
        .iter()
        .map(|name| normalize_name_for_rotation(name))
        .collect::<Result<Vec<_>>>()?;
    let rotates_default = default_cert.is_some();
    state
        .tls_resolver
        .apply_patch(crate::server_tls::ResolverPatch {
            default_cert,
            unknown_sni_policy,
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

pub(crate) fn replace_sni_certs_state(state: &ServerRuntimeState, sni_json: &str) -> Result<()> {
    ensure_server_open(state)?;
    ensure_explicit_default_cert(state)?;
    let sni_certs = parse_sni_entries_json(sni_json).map_err(map_tls_rotation_error)?;
    let certs_by_name = build_sni_certs(&sni_certs)?;
    state
        .tls_resolver
        .replace_sni_certs(certs_by_name)
        .map_err(map_internal_error)?;
    Ok(())
}

pub(crate) fn upsert_sni_cert_state(
    state: &ServerRuntimeState,
    server_name: &str,
    cert_pem: &str,
    key_pem: &str,
) -> Result<()> {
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

pub(crate) fn remove_sni_cert_state(state: &ServerRuntimeState, server_name: &str) -> Result<()> {
    ensure_server_open(state)?;
    ensure_explicit_default_cert(state)?;
    let normalized = normalize_name_for_rotation(server_name)?;
    let removed = state
        .tls_resolver
        .remove_sni_cert(&normalized)
        .map_err(map_internal_error)?;
    if !removed {
        return Err(map_tls_rotation_error(TlsRefusal::invalid_argument(
            format!("unknown serverName entry: {}", normalized),
        )));
    }
    Ok(())
}

pub(crate) fn set_unknown_sni_policy_state(state: &ServerRuntimeState, policy: &str) -> Result<()> {
    ensure_server_open(state)?;
    ensure_explicit_default_cert(state)?;
    let policy = parse_unknown_sni_policy(Some(policy)).map_err(map_tls_rotation_error)?;
    state
        .tls_resolver
        .set_unknown_sni_policy(policy)
        .map_err(map_internal_error)?;
    Ok(())
}

pub(crate) fn tls_snapshot_from_state(
    state: &ServerRuntimeState,
) -> Result<crate::metrics::ServerTlsSnapshot> {
    let snapshot = state
        .tls_resolver
        .tls_snapshot()
        .map_err(map_internal_error)?;
    Ok(crate::metrics::ServerTlsSnapshot {
        sni_server_names: snapshot.sni_server_names,
        unknown_sni_policy: match snapshot.unknown_sni_policy {
            crate::server_tls::UnknownSniPolicy::Reject => "reject".to_string(),
            crate::server_tls::UnknownSniPolicy::Default => "default".to_string(),
        },
    })
}
