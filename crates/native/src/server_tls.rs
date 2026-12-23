use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, RwLock, RwLockReadGuard, RwLockWriteGuard};

use idna::AsciiDenyList;
use idna::uts46::{DnsLength, Hyphens, Uts46};
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use rustls::server::{ClientHello, ResolvesServerCert};
use rustls::sign::CertifiedKey;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum UnknownSniPolicy {
    #[default]
    Reject,
    Default,
}

#[derive(Clone, Debug)]
pub(crate) struct SniCertConfig {
    pub(crate) server_name: String,
    pub(crate) cert_pem: String,
    pub(crate) key_pem: String,
}

#[derive(Clone, Default)]
pub(crate) struct ResolverConfig {
    pub(crate) default_cert_pem: String,
    pub(crate) default_key_pem: String,
    /// Serve a generated certificate (development only), in place of the pair.
    pub(crate) self_signed: bool,
    pub(crate) sni_certs: Vec<SniCertConfig>,
    /// `None` is [`UnknownSniPolicy::Reject`].
    pub(crate) unknown_sni_policy: Option<UnknownSniPolicy>,
}

impl std::fmt::Debug for ResolverConfig {
    /// Leaves the key material out.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ResolverConfig")
            .field("self_signed", &self.self_signed)
            .field("sni_certs", &self.sni_certs.len())
            .field("unknown_sni_policy", &self.unknown_sni_policy)
            .finish_non_exhaustive()
    }
}

/// A partial TLS update as the caller gives it. An omitted field keeps its
/// current value, and `sni` replaces the whole map.
#[derive(Default)]
pub(crate) struct TlsUpdate {
    pub(crate) cert_pem: Option<String>,
    pub(crate) key_pem: Option<String>,
    pub(crate) sni: Option<Vec<SniCertConfig>>,
    pub(crate) sni_upsert: Option<Vec<SniCertConfig>>,
    pub(crate) sni_remove: Option<Vec<String>>,
    pub(crate) unknown_sni_policy: Option<UnknownSniPolicy>,
}

/// A validated partial TLS update. `None` / empty fields leave that part of
/// the live configuration as it is; names are already normalized.
#[derive(Default)]
pub(crate) struct ResolverPatch {
    pub(crate) default_cert: Option<Arc<CertifiedKey>>,
    pub(crate) unknown_sni_policy: Option<UnknownSniPolicy>,
    pub(crate) replace_sni: Option<HashMap<SniName, Arc<CertifiedKey>>>,
    pub(crate) remove_sni: Vec<SniName>,
    pub(crate) upsert_sni: HashMap<SniName, Arc<CertifiedKey>>,
}

pub(super) type ParsedResolverConfig = (
    Arc<CertifiedKey>,
    HashMap<SniName, Arc<CertifiedKey>>,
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
    pub(super) certs_by_name: HashMap<SniName, Arc<CertifiedKey>>,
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
        certs_by_name: HashMap<SniName, Arc<CertifiedKey>>,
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

    /// A poisoned lock is used as it is: every writer checks first and then
    /// only assigns whole values, so no panic can leave one half made.
    pub(super) fn read(&self) -> RwLockReadGuard<'_, ResolverSnapshot> {
        self.inner.read().unwrap_or_else(|e| e.into_inner())
    }

    fn write(&self) -> RwLockWriteGuard<'_, ResolverSnapshot> {
        self.inner.write().unwrap_or_else(|e| e.into_inner())
    }

    pub(crate) fn replace_default(&self, default_cert: Arc<CertifiedKey>) {
        self.write().default_cert = default_cert;
    }

    /// Applies a validated TLS patch under one write lock: whole-map
    /// replacement, then removals (checked against the map after the
    /// replacement), then upserts, with the cap enforced on the resulting
    /// map. A refusal returns before anything is stored.
    pub(crate) fn apply_patch(&self, patch: ResolverPatch) -> std::result::Result<(), TlsRefusal> {
        let mut inner = self.write();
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

    pub(crate) fn replace_sni_certs(&self, certs_by_name: HashMap<SniName, Arc<CertifiedKey>>) {
        self.write().certs_by_name = certs_by_name;
    }

    pub(crate) fn upsert_sni_cert(
        &self,
        name: SniName,
        certified_key: Arc<CertifiedKey>,
    ) -> std::result::Result<(), TlsRefusal> {
        let mut inner = self.write();
        if !inner.certs_by_name.contains_key(&name) && inner.certs_by_name.len() >= MAX_SNI_ENTRIES
        {
            return Err(sni_cap_refusal());
        }
        inner.certs_by_name.insert(name, certified_key);
        Ok(())
    }

    pub(crate) fn remove_sni_cert(&self, normalized: &SniName) -> bool {
        // The guard ends with this statement, so the removed key is freed
        // after the lock is released.
        let removed = self.write().certs_by_name.remove(normalized);
        removed.is_some()
    }

    pub(crate) fn set_unknown_sni_policy(&self, unknown_sni_policy: UnknownSniPolicy) {
        self.write().unknown_sni_policy = unknown_sni_policy;
    }

    pub(crate) fn tls_snapshot(&self) -> ResolverTlsSnapshot {
        let inner = self.read();
        let mut sni_server_names = inner
            .certs_by_name
            .keys()
            .map(|name| name.as_str().to_owned())
            .collect::<Vec<_>>();
        sni_server_names.sort();
        ResolverTlsSnapshot {
            sni_server_names,
            unknown_sni_policy: inner.unknown_sni_policy,
        }
    }

    #[cfg(test)]
    pub(crate) fn default_cert_for_test(&self) -> Arc<CertifiedKey> {
        Arc::clone(&self.read().default_cert)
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
#[cfg(any(test, feature = "test-seams"))]
pub(crate) use parse_config::build_default_dev_resolver;
pub(crate) use parse_config::{
    SniName, build_server_resolver, build_server_tls_config, normalize_server_name,
    parse_certified_key, sni_cap_refusal,
};
#[cfg(test)]
pub(crate) use parse_config::{build_live_resolver_from_config, build_live_resolver_from_pem};
#[cfg(test)]
use parse_config::{parse_private_key, parse_resolver_config, wildcard_lookup_key};
pub(crate) use refusal::{MAX_SNI_ENTRIES, TlsRefusal};

#[cfg(test)]
#[path = "server_tls_tests.rs"]
mod tests;
