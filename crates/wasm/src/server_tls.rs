//! Live TLS resolver for wasm server endpoints (default + SNI map).

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use idna::uts46::{DnsLength, Hyphens, Uts46};
use idna::AsciiDenyList;
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use rustls::server::{ClientHello, ResolvesServerCert};
use rustls::sign::CertifiedKey;
use rustls::ServerConfig;

/// Upper bound on live SNI entries. Each entry pins a parsed certificate chain
/// and signing key in wasm linear memory, and incremental upserts otherwise let
/// a control path grow the map without bound.
pub const MAX_SNI_ENTRIES: usize = 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UnknownSniPolicy {
    Reject,
    Default,
}

impl UnknownSniPolicy {
    pub fn parse(value: Option<&str>) -> Result<Self, String> {
        match value.unwrap_or("reject") {
            "reject" => Ok(Self::Reject),
            "default" => Ok(Self::Default),
            other => Err(format!(
                "E_INVALID_ARGUMENT: unknownSniPolicy must be \"reject\" or \"default\", got \"{other}\""
            )),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Reject => "reject",
            Self::Default => "default",
        }
    }
}

struct ResolverState {
    default: Option<Arc<CertifiedKey>>,
    sni: HashMap<String, Arc<CertifiedKey>>,
    unknown_sni_policy: UnknownSniPolicy,
    sni_selections: u64,
    default_selections: u64,
    unknown_rejected: u64,
}

#[derive(Clone)]
pub struct LiveServerCertResolver {
    inner: Arc<Mutex<ResolverState>>,
}

impl std::fmt::Debug for LiveServerCertResolver {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("LiveServerCertResolver")
    }
}

impl LiveServerCertResolver {
    pub fn new(default: Option<Arc<CertifiedKey>>, unknown_sni_policy: UnknownSniPolicy) -> Self {
        Self {
            inner: Arc::new(Mutex::new(ResolverState {
                default,
                sni: HashMap::new(),
                unknown_sni_policy,
                sni_selections: 0,
                default_selections: 0,
                unknown_rejected: 0,
            })),
        }
    }

    pub fn snapshot_json(&self) -> String {
        let guard = self.inner.lock().expect("resolver lock");
        let mut sni_names: Vec<&str> = guard.sni.keys().map(String::as_str).collect();
        sni_names.sort_unstable();
        serde_json::json!({
            "unknownSniPolicy": guard.unknown_sni_policy.as_str(),
            "defaultCertPresent": guard.default.is_some(),
            "defaultCertHashBase64": default_cert_hash(guard.default.as_deref()),
            "sniServerNames": sni_names,
            "sniCertSelections": guard.sni_selections,
            "defaultCertSelections": guard.default_selections,
            "unknownSniRejectedCount": guard.unknown_rejected,
        })
        .to_string()
    }

    /// SHA-256(DER) of the current default leaf, base64-encoded — the
    /// `serverCertificateHashes` value pin clients must be told about after a
    /// rotation changes the default certificate.
    pub fn default_cert_hash_base64(&self) -> Option<String> {
        let guard = self.inner.lock().expect("resolver lock");
        default_cert_hash(guard.default.as_deref())
    }

    pub fn replace_default(&self, key: Arc<CertifiedKey>) {
        let mut guard = self.inner.lock().expect("resolver lock");
        guard.default = Some(key);
    }

    /// Replace the whole SNI map. Names must already be normalized, as
    /// `SniNameBatch::admit` returns them.
    pub fn set_sni(&self, entries: Vec<(String, Arc<CertifiedKey>)>) {
        let mut guard = self.inner.lock().expect("resolver lock");
        guard.sni = entries.into_iter().collect();
    }

    /// Insert or replace one SNI entry, leaving the rest of the map alone.
    /// The name is normalized first; returns the stored form.
    pub fn upsert_sni(&self, server_name: &str, key: Arc<CertifiedKey>) -> Result<String, String> {
        let normalized = normalize_sni_name(server_name)?;
        let mut guard = self.inner.lock().expect("resolver lock");
        guard.sni.insert(normalized.clone(), key);
        Ok(normalized)
    }

    /// Drop one SNI entry, matching on the normalized name. Returns whether a
    /// matching entry was present.
    pub fn remove_sni(&self, server_name: &str) -> Result<bool, String> {
        let normalized = normalize_sni_name(server_name)?;
        let mut guard = self.inner.lock().expect("resolver lock");
        Ok(guard.sni.remove(&normalized).is_some())
    }

    /// Configured SNI names, sorted — lets a caller simulate the result of a
    /// batch of edits before applying it.
    pub fn sni_names(&self) -> Vec<String> {
        let mut names: Vec<String> = self
            .inner
            .lock()
            .expect("resolver lock")
            .sni
            .keys()
            .cloned()
            .collect();
        names.sort_unstable();
        names
    }

    pub fn set_unknown_policy(&self, policy: UnknownSniPolicy) {
        let mut guard = self.inner.lock().expect("resolver lock");
        guard.unknown_sni_policy = policy;
    }
}

impl ResolvesServerCert for LiveServerCertResolver {
    fn resolve(&self, client_hello: ClientHello<'_>) -> Option<Arc<CertifiedKey>> {
        let mut guard = self.inner.lock().ok()?;
        if let Some(name) = client_hello.server_name() {
            // A name that does not normalize can match no entry, so it is an
            // unknown name and follows the unknown-SNI policy, as on native.
            if let Ok(key) = normalize_sni_name(name) {
                let found = guard.sni.get(&key).map(Arc::clone).or_else(|| {
                    wildcard_lookup_key(&key).and_then(|wild| guard.sni.get(&wild).map(Arc::clone))
                });
                if let Some(key) = found {
                    guard.sni_selections = guard.sni_selections.saturating_add(1);
                    return Some(key);
                }
            }
            // Empty SNI map => default cert serves all names (dev / single-cert).
            if !guard.sni.is_empty() {
                match guard.unknown_sni_policy {
                    UnknownSniPolicy::Reject => {
                        guard.unknown_rejected = guard.unknown_rejected.saturating_add(1);
                        return None;
                    }
                    UnknownSniPolicy::Default => {}
                }
            }
        }
        guard.default_selections = guard.default_selections.saturating_add(1);
        guard.default.clone()
    }
}

mod sni_config;

pub use sni_config::{
    certified_key_from_der, certified_key_from_pem, install_resolver, normalize_sni_name,
    server_config_with_live_resolver, server_config_with_live_resolver_key, SniNameBatch,
};
use sni_config::{default_cert_hash, wildcard_lookup_key};

#[cfg(test)]
#[path = "server_tls_tests.rs"]
mod tests;
