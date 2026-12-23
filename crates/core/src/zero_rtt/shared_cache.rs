//! Shared TLS identity cache and bounded LRU map for 0-RTT.

use super::*;

/// Logical client identity: everything that shapes TLS trust. Two connects
/// with equal keys share one rustls config (and thus one ticket store and one
/// verifier Arc, which is what rustls requires for resumption to happen).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct TlsIdentityKey {
    pub insecure_skip_verify: bool,
    pub ca_pem_sha256: Option<[u8; 32]>,
    pub pinned_hashes: Vec<[u8; 32]>,
}

impl TlsIdentityKey {
    pub fn new(
        insecure_skip_verify: bool,
        ca_pem: Option<&str>,
        pinned_hashes: &[[u8; 32]],
    ) -> Self {
        let ca_pem_sha256 = ca_pem.map(|pem| {
            let mut hasher = Sha256::new();
            hasher.update(pem.as_bytes());
            hasher.finalize().into()
        });
        Self {
            insecure_skip_verify,
            ca_pem_sha256,
            // Order and repeats carry no meaning: equal pin sets must share
            // one cache entry (and the tickets in it).
            pinned_hashes: {
                let mut pins = pinned_hashes.to_vec();
                pins.sort_unstable();
                pins.dedup();
                pins
            },
        }
    }
}

pub(super) struct SharedTlsEntry {
    pub(super) config: rustls::ClientConfig,
    pub(super) store: Arc<ZeroRttTicketStore>,
}

impl SharedTlsEntry {
    fn parts(&self) -> (rustls::ClientConfig, Arc<ZeroRttTicketStore>) {
        (self.config.clone(), Arc::clone(&self.store))
    }
}

/// Distinct TLS identities kept with 0-RTT enabled. An identity with pins or
/// a `caPem` owns its own root store (a few hundred KB, unmeasured), and
/// pinned certificates rotate at least every 14 days, so an app that rotates
/// them would otherwise grow this forever. 64 covers every identity a real
/// client keeps alive at once with room to spare; evicting one only costs a
/// full handshake on its next connect.
pub(super) const MAX_SHARED_TLS_IDENTITIES: usize = 64;
/// Exported vaults not yet imported. A token that is never imported would pin
/// its tickets for the life of the process. 256 tokens is far more than any
/// export/import pairing keeps in flight (each is consumed on import).
pub(super) const MAX_VAULTS: usize = 256;

/// Fixed-capacity map that drops the least recently used entry when a new key
/// would exceed the cap. Lookups that hit refresh the entry. Linear eviction
/// scan: the caps are tiny and eviction is rare.
pub(super) struct LruMap<K, V> {
    pub(super) cap: usize,
    pub(super) tick: u64,
    pub(super) entries: HashMap<K, (u64, V)>,
}

impl<K: Eq + std::hash::Hash + Clone, V> LruMap<K, V> {
    pub(super) fn new(cap: usize) -> Self {
        Self {
            cap: cap.max(1),
            tick: 0,
            entries: HashMap::new(),
        }
    }

    #[cfg(test)]
    pub(super) fn len(&self) -> usize {
        self.entries.len()
    }

    pub(super) fn next_tick(&mut self) -> u64 {
        self.tick += 1;
        self.tick
    }

    pub(super) fn get(&mut self, key: &K) -> Option<&V> {
        let tick = self.next_tick();
        self.entries.get_mut(key).map(|(used, value)| {
            *used = tick;
            &*value
        })
    }

    /// Insert, returning the evicted least-recently-used entry if the map was
    /// full of other keys.
    pub(super) fn insert(&mut self, key: K, value: V) -> Option<V> {
        let tick = self.next_tick();
        let mut evicted = None;
        if !self.entries.contains_key(&key) && self.entries.len() >= self.cap {
            let victim = self
                .entries
                .iter()
                .min_by_key(|(_, (used, _))| *used)
                .map(|(k, _)| k.clone());
            if let Some(victim) = victim {
                evicted = self.entries.remove(&victim).map(|(_, v)| v);
            }
        }
        self.entries.insert(key, (tick, value));
        evicted
    }

    pub(super) fn remove(&mut self, key: &K) -> Option<V> {
        self.entries.remove(key).map(|(_, v)| v)
    }
}

pub(super) type SharedTlsCache = Mutex<LruMap<TlsIdentityKey, SharedTlsEntry>>;

/// The TLS identities and exported vaults one engine's 0-RTT connects share.
pub struct ZeroRttState {
    pub(super) identities: SharedTlsCache,
    pub(super) vaults: super::vault::VaultCache,
}

impl Default for ZeroRttState {
    fn default() -> Self {
        Self {
            identities: Mutex::new(LruMap::new(MAX_SHARED_TLS_IDENTITIES)),
            vaults: Mutex::new(LruMap::new(MAX_VAULTS)),
        }
    }
}

/// Get (building on first use) the shared TLS config + ticket store for a
/// client identity. Callers must pass the SAME `ca_pem` that produced the
/// key's hash; it is only used on the first (cache-miss) build.
pub fn shared_tls_for_identity(
    state: &ZeroRttState,
    key: &TlsIdentityKey,
    ca_pem: Option<&str>,
    pinned_hashes: &[[u8; 32]],
) -> std::result::Result<(rustls::ClientConfig, Arc<ZeroRttTicketStore>), String> {
    shared_tls_in(&state.identities, key, ca_pem, pinned_hashes)
}

/// Evicting an entry only drops the map's reference. A live connection holds
/// a clone of the `ClientConfig`, whose `resumption` owns an `Arc` of the
/// store, so it keeps working; the store is freed with its last holder. The
/// store is deliberately not cleared on eviction: a connect in flight may be
/// about to take a ticket from it or add one.
pub(super) fn shared_tls_in(
    cache: &SharedTlsCache,
    key: &TlsIdentityKey,
    ca_pem: Option<&str>,
    pinned_hashes: &[[u8; 32]],
) -> std::result::Result<(rustls::ClientConfig, Arc<ZeroRttTicketStore>), String> {
    shared_tls_with(cache, key, || {
        crate::client::build_client_tls_parts(key.insecure_skip_verify, ca_pem, pinned_hashes)
    })
}

/// A miss builds without holding the cache lock, so a slow build (on a vault
/// import from the JavaScript thread with nothing preloaded, the platform root
/// read, which spec 3.12 Rev2 leaves there) does not stall every 0-RTT connect
/// on `wt-client` behind it. Two racing misses both build; the later one takes
/// the entry the first inserted, config and store together, so an identity
/// keeps one ticket store.
pub(super) fn shared_tls_with(
    cache: &SharedTlsCache,
    key: &TlsIdentityKey,
    build: impl FnOnce() -> std::result::Result<rustls::ClientConfig, String>,
) -> std::result::Result<(rustls::ClientConfig, Arc<ZeroRttTicketStore>), String> {
    let lock = || {
        cache
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    };
    if let Some(entry) = lock().get(key) {
        return Ok(entry.parts());
    }
    let store = Arc::new(ZeroRttTicketStore::default());
    let mut config = build()?;
    config.resumption =
        rustls::client::Resumption::store(Arc::clone(&store) as Arc<dyn ClientSessionStore>);
    let mut cache = lock();
    if let Some(entry) = cache.get(key) {
        return Ok(entry.parts());
    }
    cache.insert(
        key.clone(),
        SharedTlsEntry {
            config: config.clone(),
            store: Arc::clone(&store),
        },
    );
    Ok((config, store))
}

pub(super) fn existing_store_for_identity(
    state: &ZeroRttState,
    key: &TlsIdentityKey,
) -> Option<Arc<ZeroRttTicketStore>> {
    state
        .identities
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .get(key)
        .map(|entry| Arc::clone(&entry.store))
}

/// Per-connection 0-RTT status carried on the client session handle.
#[derive(Clone)]
pub struct ZeroRttHandleState {
    /// Early data was offered on this connect (a resumption ticket carrying
    /// an early-data allowance was consumed for it).
    pub has_0rtt: bool,
    /// Result of `Connection::handshake_confirmed()`; empty until the
    /// handshake completes (or the connection dies, which also resolves it).
    pub accepted: Arc<std::sync::OnceLock<bool>>,
}
