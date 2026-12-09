//! WtEndpoint live TLS/SNI certificate rotation.

use super::*;

type SniMap = Vec<(String, std::sync::Arc<rustls::sign::CertifiedKey>)>;

struct TlsUpdate {
    default_ck: Option<std::sync::Arc<rustls::sign::CertifiedKey>>,
    next_policy: Option<crate::server_tls::UnknownSniPolicy>,
    next_sni: Option<SniMap>,
    next_upserts: SniMap,
    next_removals: Vec<String>,
}

impl WtEndpoint {
    pub fn update_tls_json(&self, config_json: &str) -> String {
        let Some(resolver) = &self.tls_resolver else {
            return serde_json::json!({
                "error": "E_UNSUPPORTED_ARGUMENT: live TLS resolver unavailable on this endpoint"
            })
            .to_string();
        };
        let update = match Self::validate_tls_update(resolver, config_json) {
            Ok(update) => update,
            Err(error_json) => return error_json,
        };
        Self::apply_tls_update(resolver, update)
    }

    fn validate_tls_update(
        resolver: &crate::server_tls::LiveServerCertResolver,
        config_json: &str,
    ) -> Result<TlsUpdate, String> {
        let parsed: serde_json::Value =
            match serde_json::from_str(config_json) {
                Ok(v) => v,
                Err(e) => return Err(
                    serde_json::json!({ "error": format!("E_INVALID_ARGUMENT: config json: {e}") })
                        .to_string(),
                ),
            };

        // Validate every field before mutating the live resolver (fail-closed).
        let default_ck = match (
            parsed.get("certPem").and_then(|v| v.as_str()),
            parsed.get("keyPem").and_then(|v| v.as_str()),
        ) {
            (Some(cert), Some(key)) => match crate::server_tls::certified_key_from_pem(cert, key) {
                Ok(ck) => Some(ck),
                Err(e) => return Err(serde_json::json!({ "error": e }).to_string()),
            },
            (None, None) => None,
            _ => return Err(serde_json::json!({
                "error": "E_INVALID_ARGUMENT: certPem and keyPem must both be set or both omitted"
            })
            .to_string()),
        };
        let next_policy =
            if let Some(policy) = parsed.get("unknownSniPolicy").and_then(|v| v.as_str()) {
                match crate::server_tls::UnknownSniPolicy::parse(Some(policy)) {
                    Ok(p) => Some(p),
                    Err(e) => return Err(serde_json::json!({ "error": e }).to_string()),
                }
            } else {
                None
            };
        let next_sni = if parsed.get("sni").and_then(|v| v.as_array()).is_some() {
            let mapped = match parse_sni_entries(parsed.get("sni")) {
                Ok(v) => v,
                Err(e) => return Err(serde_json::json!({ "error": e }).to_string()),
            };
            if mapped.len() > crate::server_tls::MAX_SNI_ENTRIES {
                return Err(serde_json::json!({
                    "error": format!(
                        "E_LIMIT_EXCEEDED: sni map exceeds the {} entry cap",
                        crate::server_tls::MAX_SNI_ENTRIES
                    )
                })
                .to_string());
            }
            Some(mapped)
        } else {
            None
        };

        let (next_upserts, next_removals) = Self::validate_sni_edits(resolver, &next_sni, &parsed)?;
        Ok(TlsUpdate {
            default_ck,
            next_policy,
            next_sni,
            next_upserts,
            next_removals,
        })
    }

    fn parse_sni_removals(parsed: &serde_json::Value) -> Result<Vec<String>, String> {
        match parsed.get("sniRemove") {
            None => Ok(Vec::new()),
            Some(serde_json::Value::Array(names)) => {
                let mut out = Vec::with_capacity(names.len());
                for name in names {
                    let Some(n) = name.as_str() else {
                        return Err(serde_json::json!({
                            "error": "E_INVALID_ARGUMENT: sniRemove entries must be strings"
                        })
                        .to_string());
                    };
                    match crate::server_tls::normalize_sni_name(n) {
                        Ok(normalized) => out.push(normalized),
                        Err(detail) => {
                            return Err(serde_json::json!({
                                "error": format!("E_INVALID_ARGUMENT: {detail}")
                            })
                            .to_string())
                        }
                    }
                }
                Ok(out)
            }
            Some(_) => Err(
                serde_json::json!({ "error": "E_INVALID_ARGUMENT: sniRemove must be an array" })
                    .to_string(),
            ),
        }
    }

    fn validate_sni_edits(
        resolver: &crate::server_tls::LiveServerCertResolver,
        next_sni: &Option<SniMap>,
        parsed: &serde_json::Value,
    ) -> Result<(SniMap, Vec<String>), String> {
        // Incremental map edits. Validated here so a bad PEM or an over-cap
        // insert leaves the live resolver untouched.
        let next_upserts = match parse_sni_entries(parsed.get("sniUpsert")) {
            Ok(v) => v,
            Err(e) => return Err(serde_json::json!({ "error": e }).to_string()),
        };
        let next_removals = Self::parse_sni_removals(parsed)?;

        // A removal must name an entry that exists once the whole-map
        // replacement (if any) is in place, matching native `removeSniCert`.
        // Checked before anything is applied so a refusal changes nothing.
        if !next_removals.is_empty() {
            let known: Vec<String> = match &next_sni {
                Some(mapped) => mapped.iter().map(|(n, _)| n.clone()).collect(),
                None => resolver.sni_names(),
            };
            if let Some(unknown) = next_removals.iter().find(|r| !known.contains(r)) {
                return Err(serde_json::json!({
                    "error": format!("E_INVALID_ARGUMENT: unknown serverName entry: {unknown}")
                })
                .to_string());
            }
        }

        // Simulate the resulting name set before touching anything, so an
        // over-cap batch is rejected wholesale rather than half-applied. Order
        // matches application order: replace, then remove, then upsert.
        if !next_upserts.is_empty() {
            let mut names: Vec<String> = match &next_sni {
                Some(mapped) => mapped.iter().map(|(n, _)| n.clone()).collect(),
                None => resolver.sni_names(),
            };
            names.retain(|n| !next_removals.contains(n));
            for (name, _) in &next_upserts {
                if !names.contains(name) {
                    names.push(name.clone());
                }
            }
            if names.len() > crate::server_tls::MAX_SNI_ENTRIES {
                return Err(serde_json::json!({
                    "error": format!(
                        "E_LIMIT_EXCEEDED: sni map would exceed the {} entry cap",
                        crate::server_tls::MAX_SNI_ENTRIES
                    )
                })
                .to_string());
            }
        }
        Ok((next_upserts, next_removals))
    }

    fn apply_tls_update(
        resolver: &crate::server_tls::LiveServerCertResolver,
        update: TlsUpdate,
    ) -> String {
        let TlsUpdate {
            default_ck,
            next_policy,
            next_sni,
            next_upserts,
            next_removals,
        } = update;

        let mut default_cert_rotated = false;
        if let Some(ck) = default_ck {
            resolver.replace_default(ck);
            default_cert_rotated = true;
        }
        if let Some(p) = next_policy {
            resolver.set_unknown_policy(p);
        }
        if let Some(mapped) = next_sni {
            resolver.set_sni(mapped);
        }
        let mut sni_removed = 0u64;
        // Names are already normalized and validated, so neither call can fail.
        for name in &next_removals {
            if resolver.remove_sni(name) == Ok(true) {
                sni_removed += 1;
            }
        }
        let sni_upserted = next_upserts.len() as u64;
        for (name, ck) in next_upserts {
            let _ = resolver.upsert_sni(&name, ck);
        }
        // Pin clients trust a specific cert hash; when the default cert just
        // changed, hand back the new hash so the caller can redistribute it
        // out-of-band instead of silently breaking existing pinned clients.
        let mut result = serde_json::json!({ "ok": true });
        if default_cert_rotated {
            result["defaultCertHashBase64"] =
                serde_json::json!(resolver.default_cert_hash_base64());
        }
        if sni_upserted > 0 {
            result["sniUpserted"] = serde_json::json!(sni_upserted);
        }
        if !next_removals.is_empty() {
            result["sniRemoved"] = serde_json::json!(sni_removed);
        }
        result.to_string()
    }
}
