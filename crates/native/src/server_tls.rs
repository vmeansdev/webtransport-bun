use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, RwLock};

use idna::uts46::{DnsLength, Hyphens, Uts46};
use idna::AsciiDenyList;
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use rustls::server::{ClientHello, ResolvesServerCert};
use rustls::sign::CertifiedKey;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum UnknownSniPolicy {
    Reject,
    Default,
}

#[derive(Clone, Debug)]
pub(crate) struct SniCertConfig {
    pub(crate) server_name: String,
    pub(crate) cert_pem: String,
    pub(crate) key_pem: String,
}

#[derive(Clone, Debug)]
pub(crate) struct ResolverConfig {
    pub(crate) default_cert_pem: String,
    pub(crate) default_key_pem: String,
    pub(crate) sni_certs: Vec<SniCertConfig>,
    pub(crate) unknown_sni_policy: UnknownSniPolicy,
}

/// A validated partial TLS update. `None` / empty fields leave that part of
/// the live configuration as it is; names are already normalized.
#[derive(Default)]
pub(crate) struct ResolverPatch {
    pub(crate) default_cert: Option<Arc<CertifiedKey>>,
    pub(crate) unknown_sni_policy: Option<UnknownSniPolicy>,
    pub(crate) replace_sni: Option<HashMap<String, Arc<CertifiedKey>>>,
    pub(crate) remove_sni: Vec<String>,
    pub(crate) upsert_sni: HashMap<String, Arc<CertifiedKey>>,
}

pub(super) type ParsedResolverConfig = (
    Arc<CertifiedKey>,
    HashMap<String, Arc<CertifiedKey>>,
    UnknownSniPolicy,
);

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ResolverTlsSnapshot {
    pub(crate) sni_server_names: Vec<String>,
    pub(crate) unknown_sni_policy: UnknownSniPolicy,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ResolverMetricsSnapshot {
    pub(crate) sni_cert_selections: u64,
    pub(crate) default_cert_selections: u64,
    pub(crate) unknown_sni_rejected_count: u64,
}

#[derive(Clone)]
pub(super) struct ResolverSnapshot {
    pub(super) default_cert: Arc<CertifiedKey>,
    pub(super) certs_by_name: HashMap<String, Arc<CertifiedKey>>,
    pub(super) unknown_sni_policy: UnknownSniPolicy,
}

impl std::fmt::Debug for ResolverSnapshot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ResolverSnapshot")
            .field("default_cert", &"<redacted>")
            .field(
                "certs_by_name",
                &self.certs_by_name.keys().collect::<Vec<_>>(),
            )
            .finish()
    }
}

#[derive(Debug)]
pub(crate) struct LiveServerCertResolver {
    pub(super) inner: RwLock<ResolverSnapshot>,
    pub(super) sni_cert_selections: AtomicU64,
    pub(super) default_cert_selections: AtomicU64,
    pub(super) unknown_sni_rejected_count: AtomicU64,
}

impl LiveServerCertResolver {
    pub(crate) fn new(
        default_cert: Arc<CertifiedKey>,
        certs_by_name: HashMap<String, Arc<CertifiedKey>>,
        unknown_sni_policy: UnknownSniPolicy,
    ) -> Self {
        Self {
            inner: RwLock::new(ResolverSnapshot {
                default_cert,
                certs_by_name,
                unknown_sni_policy,
            }),
            sni_cert_selections: AtomicU64::new(0),
            default_cert_selections: AtomicU64::new(0),
            unknown_sni_rejected_count: AtomicU64::new(0),
        }
    }

    pub(crate) fn replace_default(
        &self,
        default_cert: Arc<CertifiedKey>,
    ) -> std::result::Result<(), String> {
        let mut inner = self
            .inner
            .write()
            .map_err(|_| "server cert resolver lock poisoned".to_string())?;
        inner.default_cert = default_cert;
        Ok(())
    }

    /// Applies a validated TLS patch under one write lock: whole-map
    /// replacement, then removals (checked against the map after the
    /// replacement), then upserts, with the cap enforced on the resulting
    /// map. A refusal returns before anything is stored.
    pub(crate) fn apply_patch(&self, patch: ResolverPatch) -> std::result::Result<(), TlsRefusal> {
        let mut inner = self
            .inner
            .write()
            .map_err(|_| TlsRefusal::internal("server cert resolver lock poisoned"))?;
        let mut next = match patch.replace_sni {
            Some(replacement) => replacement,
            None => inner.certs_by_name.clone(),
        };
        if let Some(unknown) = patch
            .remove_sni
            .iter()
            .find(|name| !next.contains_key(name.as_str()))
        {
            return Err(TlsRefusal::invalid_argument(format!(
                "unknown serverName entry: {unknown}"
            )));
        }
        for name in &patch.remove_sni {
            next.remove(name);
        }
        next.extend(patch.upsert_sni);
        if next.len() > MAX_SNI_ENTRIES {
            return Err(sni_cap_refusal());
        }
        if let Some(default_cert) = patch.default_cert {
            inner.default_cert = default_cert;
        }
        if let Some(policy) = patch.unknown_sni_policy {
            inner.unknown_sni_policy = policy;
        }
        inner.certs_by_name = next;
        Ok(())
    }

    pub(crate) fn replace_sni_certs(
        &self,
        certs_by_name: HashMap<String, Arc<CertifiedKey>>,
    ) -> std::result::Result<(), String> {
        let mut inner = self
            .inner
            .write()
            .map_err(|_| "server cert resolver lock poisoned".to_string())?;
        inner.certs_by_name = certs_by_name;
        Ok(())
    }

    pub(crate) fn upsert_sni_cert(
        &self,
        server_name: &str,
        certified_key: Arc<CertifiedKey>,
    ) -> std::result::Result<String, TlsRefusal> {
        let normalized =
            normalize_server_name(server_name).map_err(TlsRefusal::invalid_argument)?;
        let mut inner = self
            .inner
            .write()
            .map_err(|_| TlsRefusal::internal("server cert resolver lock poisoned"))?;
        if !inner.certs_by_name.contains_key(&normalized)
            && inner.certs_by_name.len() >= MAX_SNI_ENTRIES
        {
            return Err(sni_cap_refusal());
        }
        inner
            .certs_by_name
            .insert(normalized.clone(), certified_key);
        Ok(normalized)
    }

    pub(crate) fn remove_sni_cert(&self, server_name: &str) -> std::result::Result<bool, String> {
        let normalized = normalize_server_name(server_name)?;
        let mut inner = self
            .inner
            .write()
            .map_err(|_| "server cert resolver lock poisoned".to_string())?;
        Ok(inner.certs_by_name.remove(&normalized).is_some())
    }

    pub(crate) fn set_unknown_sni_policy(
        &self,
        unknown_sni_policy: UnknownSniPolicy,
    ) -> std::result::Result<(), String> {
        let mut inner = self
            .inner
            .write()
            .map_err(|_| "server cert resolver lock poisoned".to_string())?;
        inner.unknown_sni_policy = unknown_sni_policy;
        Ok(())
    }

    pub(crate) fn tls_snapshot(&self) -> std::result::Result<ResolverTlsSnapshot, String> {
        let inner = self
            .inner
            .read()
            .map_err(|_| "server cert resolver lock poisoned".to_string())?;
        let mut sni_server_names = inner.certs_by_name.keys().cloned().collect::<Vec<_>>();
        sni_server_names.sort();
        Ok(ResolverTlsSnapshot {
            sni_server_names,
            unknown_sni_policy: inner.unknown_sni_policy,
        })
    }

    #[cfg(test)]
    pub(crate) fn default_cert_for_test(&self) -> Arc<CertifiedKey> {
        Arc::clone(&self.inner.read().expect("resolver lock").default_cert)
    }

    pub(crate) fn metrics_snapshot(&self) -> ResolverMetricsSnapshot {
        ResolverMetricsSnapshot {
            sni_cert_selections: self.sni_cert_selections.load(Ordering::Relaxed),
            default_cert_selections: self.default_cert_selections.load(Ordering::Relaxed),
            unknown_sni_rejected_count: self.unknown_sni_rejected_count.load(Ordering::Relaxed),
        }
    }
}

mod parse_config;
mod refusal;
#[cfg(test)]
pub(crate) use parse_config::build_live_resolver_from_pem;
pub(crate) use parse_config::{
    build_default_dev_resolver, build_live_resolver_from_config, build_server_tls_config,
    normalize_server_name, parse_certified_key, sni_cap_refusal,
};
#[cfg(test)]
use parse_config::{parse_private_key, parse_resolver_config, wildcard_lookup_key};
pub(crate) use refusal::{TlsRefusal, MAX_SNI_ENTRIES};

#[cfg(test)]
#[path = "server_tls_tests.rs"]
mod tests;
