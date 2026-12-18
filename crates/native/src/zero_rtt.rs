//! Client-side 0-RTT support: shared TLS configurations, the in-memory ticket
//! store, and the opaque vault.
//!
//! rustls gates resumption on **pointer identity** of the certificate verifier
//! (`Weak::ptr_eq` inside `compatible_config`), so a fresh `ClientConfig` per
//! connect silently never resumes — no error, just a full handshake every
//! time. This module therefore builds ONE rustls `ClientConfig` per logical
//! client identity (TLS trust inputs) and hands out clones; cloning preserves
//! every `Arc`, including the verifier and the ticket store.
//!
//! Tickets are held in memory only. rustls session values are not publicly
//! serializable, so durable persistence is out of scope; the vault moves live
//! ticket values between identities inside this process behind an opaque
//! token, mirroring the wasm backend's process-local vault shape.

use napi_derive::napi;
use once_cell::sync::Lazy;
use rustls::client::ClientSessionStore;
use rustls::pki_types::ServerName;
use sha2::{Digest, Sha256};
use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

/// Sizing for the shared resumption store (set on the shared config's
/// `resumption` field via `Resumption::store`). Servers hand out several
/// tickets per connection; 8 per server covers reconnect bursts.
pub(super) const MAX_TICKETS_PER_SERVER: usize = 8;
/// Bound on distinct servers remembered per client identity.
pub(super) const MAX_SERVERS: usize = 256;

pub(super) type TicketQueue = VecDeque<rustls::client::Tls13ClientSessionValue>;

#[derive(Debug, Default)]
pub(super) struct StoreInner {
    pub(super) kx_hints: HashMap<ServerName<'static>, rustls::NamedGroup>,
    pub(super) tickets: HashMap<ServerName<'static>, TicketQueue>,
}

/// Take-once in-memory ticket store shared by every connect of one client
/// identity. Implements the rustls `ClientSessionStore` contract: each ticket
/// is returned at most once.
#[derive(Debug, Default)]
pub struct ZeroRttTicketStore {
    pub(super) inner: Mutex<StoreInner>,
}

impl ZeroRttTicketStore {
    pub(super) fn lock(&self) -> MutexGuard<'_, StoreInner> {
        // A poisoned lock only means a panic elsewhere mid-mutation; ticket
        // state is advisory (worst case: a lost or extra full handshake).
        self.inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Move tickets out of this store (all servers, or one) for vault export.
    pub(super) fn drain_tickets(
        &self,
        server: Option<&ServerName<'static>>,
    ) -> Vec<(ServerName<'static>, TicketQueue)> {
        let mut inner = self.lock();
        match server {
            Some(name) => inner
                .tickets
                .remove(name)
                .map(|q| vec![(name.clone(), q)])
                .unwrap_or_default(),
            None => inner.tickets.drain().collect(),
        }
    }

    /// Merge vault contents back into this store, respecting the caps.
    pub(super) fn absorb(&self, contents: Vec<(ServerName<'static>, TicketQueue)>) {
        let mut inner = self.lock();
        for (name, queue) in contents {
            if inner.tickets.len() >= MAX_SERVERS && !inner.tickets.contains_key(&name) {
                continue;
            }
            let slot = inner.tickets.entry(name).or_default();
            for value in queue {
                if slot.len() >= MAX_TICKETS_PER_SERVER {
                    slot.pop_front();
                }
                slot.push_back(value);
            }
        }
    }

    /// Drops all but the newest ticket; false when there is none.
    #[cfg(test)]
    pub(crate) fn keep_one_ticket(&self, server: &ServerName<'static>) -> bool {
        self.lock().tickets.get_mut(server).is_some_and(|queue| {
            queue.drain(..queue.len().saturating_sub(1));
            !queue.is_empty()
        })
    }

    #[cfg(test)]
    pub(super) fn ticket_count(&self, server: &ServerName<'static>) -> usize {
        self.lock().tickets.get(server).map_or(0, |q| q.len())
    }
}

impl ClientSessionStore for ZeroRttTicketStore {
    fn set_kx_hint(&self, server_name: ServerName<'static>, group: rustls::NamedGroup) {
        let mut inner = self.lock();
        if inner.kx_hints.len() >= MAX_SERVERS && !inner.kx_hints.contains_key(&server_name) {
            return;
        }
        inner.kx_hints.insert(server_name, group);
    }

    fn kx_hint(&self, server_name: &ServerName<'_>) -> Option<rustls::NamedGroup> {
        self.lock().kx_hints.get(&server_name.to_owned()).copied()
    }

    // TLS 1.2 never happens here: the shared config pins TLS 1.3 (QUIC).
    fn set_tls12_session(
        &self,
        _server_name: ServerName<'static>,
        _value: rustls::client::Tls12ClientSessionValue,
    ) {
    }

    fn tls12_session(
        &self,
        _server_name: &ServerName<'_>,
    ) -> Option<rustls::client::Tls12ClientSessionValue> {
        None
    }

    fn remove_tls12_session(&self, _server_name: &ServerName<'static>) {}

    fn insert_tls13_ticket(
        &self,
        server_name: ServerName<'static>,
        value: rustls::client::Tls13ClientSessionValue,
    ) {
        let mut inner = self.lock();
        if inner.tickets.len() >= MAX_SERVERS && !inner.tickets.contains_key(&server_name) {
            // Evict an arbitrary server rather than refusing new ones; new
            // connectivity is worth more than a stale resumption entry.
            if let Some(evict) = inner.tickets.keys().next().cloned() {
                inner.tickets.remove(&evict);
            }
        }
        let queue = inner.tickets.entry(server_name).or_default();
        if queue.len() >= MAX_TICKETS_PER_SERVER {
            queue.pop_front();
        }
        queue.push_back(value);
    }

    // Newest first: a replaced server cannot read the old one's tickets, and
    // taking oldest first spent every stale ticket, one full handshake each,
    // before the ones the new server had already issued.
    fn take_tls13_ticket(
        &self,
        server_name: &ServerName<'_>,
    ) -> Option<rustls::client::Tls13ClientSessionValue> {
        self.lock()
            .tickets
            .get_mut(&server_name.to_owned())?
            .pop_back()
    }
}

mod connect_tickets;
mod shared_cache;
mod vault;
pub use connect_tickets::ConnectTickets;
use shared_cache::{existing_store_for_identity, LruMap};
pub use shared_cache::{shared_tls_for_identity, TlsIdentityKey, ZeroRttHandleState};
#[cfg(test)]
use shared_cache::{shared_tls_in, shared_tls_with, SharedTlsCache};
#[cfg(test)]
use vault::{
    export_vault_inner, identity_from_opts_json, import_vault_inner, parse_vault_server_name,
    stash_vault, take_vault, VaultCache,
};
pub use vault::{export_zero_rtt_vault, import_zero_rtt_vault};

#[cfg(test)]
#[path = "zero_rtt_tests.rs"]
mod tests;
