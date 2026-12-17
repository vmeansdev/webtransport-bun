//! Sans-IO TLS session ticket / resumption store for QUIC 0-RTT.
//!
//! Quinn-proto + rustls need a [`ClientSessionStore`] (client tickets) and a
//! [`StoresServerSessions`] (server stateful tickets). This module owns both
//! roles behind one in-memory type so Rust loopback tests can resume with
//! early data today. JS hosts hydrate/dump via opaque vault blobs
//! ([`InMemoryTicketStore::export_client_tickets`] /
//! [`InMemoryTicketStore::import_client_tickets`]) — durable IndexedDB
//! serialization of rustls session values remains out of scope.
//!
//! Anti-replay (stateful path): server tickets are single-use via
//! [`StoresServerSessions::take`]. See SECURITY.md § "WASM 0-RTT / early data".

use std::collections::{HashMap, VecDeque};
use std::sync::{Mutex, OnceLock};

use rustls::client::ClientSessionStore;
use rustls::pki_types::ServerName;
use rustls::server::StoresServerSessions;
use rustls::{client as rustls_client, NamedGroup};

/// Opaque blob magic for process-local client-ticket vault entries (`WT0T`).
const CLIENT_TICKET_BLOB_MAGIC: &[u8; 4] = b"WT0T";
/// Cryptographically random vault token length (unguessable; not sequential).
const CLIENT_TICKET_TOKEN_LEN: usize = 32;
const CLIENT_TICKET_BLOB_LEN: usize = 4 + CLIENT_TICKET_TOKEN_LEN;
/// Max in-process vault entries; oldest dropped on overflow (SEC-11).
const MAX_CLIENT_TICKET_VAULT_ENTRIES: usize = 64;

/// Bound TLS 1.3 tickets retained per server name (matches rustls handy cache).
const MAX_TLS13_TICKETS_PER_SERVER: usize = 8;

/// Host-facing ticket persistence contract.
///
/// The wasm core never opens storage itself. Rust tests use
/// [`InMemoryTicketStore`]. A JS host can later drive the same semantics by
/// replacing the store (or wrapping callbacks) at endpoint construction.
pub trait TicketStore: ClientSessionStore + StoresServerSessions {}

impl<T> TicketStore for T where T: ClientSessionStore + StoresServerSessions {}

#[derive(Debug)]
struct ClientServerData {
    kx_hint: Option<NamedGroup>,
    tls13: VecDeque<rustls::client::Tls13ClientSessionValue>,
}

impl Default for ClientServerData {
    fn default() -> Self {
        Self {
            kx_hint: None,
            tls13: VecDeque::with_capacity(MAX_TLS13_TICKETS_PER_SERVER),
        }
    }
}

/// In-memory client + server ticket store for tests and default wasm 0-RTT.
#[derive(Debug)]
pub struct InMemoryTicketStore {
    max_servers: usize,
    client: Mutex<HashMap<ServerName<'static>, ClientServerData>>,
    /// Insertion order for crude LRU eviction of client server-name entries.
    client_order: Mutex<VecDeque<ServerName<'static>>>,
    server: Mutex<HashMap<Vec<u8>, Vec<u8>>>,
    server_order: Mutex<VecDeque<Vec<u8>>>,
    max_server_entries: usize,
}

impl InMemoryTicketStore {
    /// `capacity` bounds distinct server names (client) and server session keys.
    pub fn new(capacity: usize) -> Self {
        let capacity = capacity.max(1);
        Self {
            max_servers: capacity,
            client: Mutex::new(HashMap::new()),
            client_order: Mutex::new(VecDeque::new()),
            server: Mutex::new(HashMap::new()),
            server_order: Mutex::new(VecDeque::new()),
            max_server_entries: capacity,
        }
    }

    pub fn client_ticket_count(&self, server_name: &str) -> usize {
        let Ok(name) = ServerName::try_from(server_name.to_string()) else {
            return 0;
        };
        self.client
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&name)
            .map(|d| d.tls13.len())
            .unwrap_or(0)
    }

    pub fn server_entry_count(&self) -> usize {
        self.server.lock().unwrap_or_else(|e| e.into_inner()).len()
    }

    /// Drain all TLS 1.3 client tickets (+ kx hint) for `server_name` into an
    /// opaque process-local vault blob for JS `TicketStoreHost` persistence.
    ///
    /// Full `Tls13ClientSessionValue` serialization is not public in rustls;
    /// the blob is an in-process vault key (not durable across wasm reloads).
    pub fn export_client_tickets(&self, server_name: &str) -> Option<Vec<u8>> {
        let name = ServerName::try_from(server_name.to_string()).ok()?;
        let mut map = self.client.lock().unwrap_or_else(|e| e.into_inner());
        let data = map.remove(&name)?;
        let mut order = self.client_order.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(idx) = order.iter().position(|n| n == &name) {
            order.remove(idx);
        }
        if data.tls13.is_empty() && data.kx_hint.is_none() {
            return None;
        }
        Some(client_ticket_vault_put(ExportedClientTickets {
            server_name: name,
            kx_hint: data.kx_hint,
            tls13: data.tls13.into_iter().collect(),
        }))
    }

    /// Import opaque vault blob tickets into this store (hydrate before connect).
    pub fn import_client_tickets(&self, server_name: &str, blob: &[u8]) -> bool {
        let Ok(expected) = ServerName::try_from(server_name.to_string()) else {
            return false;
        };
        let Some(token) = parse_client_ticket_blob_token(blob) else {
            return false;
        };
        let Some(exported) = client_ticket_vault_take(&token) else {
            return false;
        };
        if exported.server_name != expected {
            // Put back under the same token so the caller's blob stays valid.
            client_ticket_vault_restore(token, exported);
            return false;
        }
        if let Some(group) = exported.kx_hint {
            self.set_kx_hint(exported.server_name.clone(), group);
        }
        for ticket in exported.tls13 {
            self.insert_tls13_ticket(exported.server_name.clone(), ticket);
        }
        true
    }

    fn touch_client_name(order: &mut VecDeque<ServerName<'static>>, name: &ServerName<'static>) {
        if let Some(idx) = order.iter().position(|n| n == name) {
            order.remove(idx);
        }
        order.push_back(name.clone());
    }
}

impl ClientSessionStore for InMemoryTicketStore {
    fn set_kx_hint(&self, server_name: ServerName<'static>, group: NamedGroup) {
        let mut map = self.client.lock().unwrap_or_else(|e| e.into_inner());
        let mut order = self.client_order.lock().unwrap_or_else(|e| e.into_inner());
        Self::touch_client_name(&mut order, &server_name);
        map.entry(server_name).or_default().kx_hint = Some(group);
        while map.len() > self.max_servers {
            if let Some(old) = order.pop_front() {
                map.remove(&old);
            } else {
                break;
            }
        }
    }

    fn kx_hint(&self, server_name: &ServerName<'_>) -> Option<NamedGroup> {
        self.client
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(server_name)
            .and_then(|d| d.kx_hint)
    }

    fn set_tls12_session(
        &self,
        _server_name: ServerName<'static>,
        _value: rustls_client::Tls12ClientSessionValue,
    ) {
        // TLS 1.2 is not enabled in this crate's rustls feature set.
    }

    fn tls12_session(
        &self,
        _server_name: &ServerName<'_>,
    ) -> Option<rustls_client::Tls12ClientSessionValue> {
        None
    }

    fn remove_tls12_session(&self, _server_name: &ServerName<'static>) {}

    fn insert_tls13_ticket(
        &self,
        server_name: ServerName<'static>,
        value: rustls_client::Tls13ClientSessionValue,
    ) {
        let mut map = self.client.lock().unwrap_or_else(|e| e.into_inner());
        let mut order = self.client_order.lock().unwrap_or_else(|e| e.into_inner());
        Self::touch_client_name(&mut order, &server_name);
        let data = map.entry(server_name).or_default();
        if data.tls13.len() >= MAX_TLS13_TICKETS_PER_SERVER {
            data.tls13.pop_front();
        }
        data.tls13.push_back(value);
        while map.len() > self.max_servers {
            if let Some(old) = order.pop_front() {
                map.remove(&old);
            } else {
                break;
            }
        }
    }

    fn take_tls13_ticket(
        &self,
        server_name: &ServerName<'static>,
    ) -> Option<rustls_client::Tls13ClientSessionValue> {
        self.client
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get_mut(server_name)
            .and_then(|d| d.tls13.pop_back())
    }
}

mod early_data;
pub use early_data::{configure_client_early_data, configure_server_early_data};
mod vault;

#[cfg(all(test, not(target_arch = "wasm32")))]
use vault::{client_ticket_vault_clear_for_test, client_ticket_vault_len_for_test};
use vault::{
    client_ticket_vault_put, client_ticket_vault_restore, client_ticket_vault_take,
    parse_client_ticket_blob_token, ExportedClientTickets,
};

#[cfg(all(test, not(target_arch = "wasm32")))]
#[path = "ticket_store_tests.rs"]
mod tests;
#[cfg(all(test, not(target_arch = "wasm32")))]
pub(crate) use tests::VAULT_TESTS;
