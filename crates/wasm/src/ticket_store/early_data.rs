//! Server session store impl and TLS 1.3 early-data configuration helpers.

use super::*;

impl StoresServerSessions for InMemoryTicketStore {
    fn put(&self, key: Vec<u8>, value: Vec<u8>) -> bool {
        let mut map = self.server.lock().unwrap_or_else(|e| e.into_inner());
        let mut order = self.server_order.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(idx) = order.iter().position(|k| k == &key) {
            order.remove(idx);
        }
        order.push_back(key.clone());
        map.insert(key, value);
        while map.len() > self.max_server_entries {
            if let Some(old) = order.pop_front() {
                map.remove(&old);
            } else {
                break;
            }
        }
        true
    }

    fn get(&self, key: &[u8]) -> Option<Vec<u8>> {
        self.server
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(key)
            .cloned()
    }

    fn take(&self, key: &[u8]) -> Option<Vec<u8>> {
        let mut map = self.server.lock().unwrap_or_else(|e| e.into_inner());
        let mut order = self.server_order.lock().unwrap_or_else(|e| e.into_inner());
        let value = map.remove(key)?;
        if let Some(idx) = order.iter().position(|k| k.as_slice() == key) {
            order.remove(idx);
        }
        Some(value)
    }

    fn can_cache(&self) -> bool {
        true
    }
}

/// Enable QUIC-compatible early data on a rustls server config.
///
/// Quinn requires `max_early_data_size == u32::MAX` (or 0). Early data with
/// rustls TLS 1.3 also requires a **stateful** session store and a disabled
/// ticketer (`NeverProducesTickets` is the rustls default when `std` is on).
/// `None` disables early data and leaves the session storage as it is.
pub fn configure_server_early_data(
    cfg: &mut rustls::ServerConfig,
    store: Option<std::sync::Arc<InMemoryTicketStore>>,
) {
    match store {
        Some(store) => {
            cfg.max_early_data_size = u32::MAX;
            cfg.session_storage = store;
        }
        None => cfg.max_early_data_size = 0,
    }
}

/// Enable client 0-RTT offering when a ticket is available in `store`.
///
/// With `None`, early data is not offered; the default rustls resumption
/// policy is left unchanged (tickets may still be cached, but
/// `enable_early_data` stays false so quinn will not send 0-RTT).
pub fn configure_client_early_data(
    cfg: &mut rustls::ClientConfig,
    store: Option<std::sync::Arc<InMemoryTicketStore>>,
) {
    cfg.enable_early_data = store.is_some();
    if let Some(store) = store {
        cfg.resumption = rustls_client::Resumption::store(store);
    }
}
