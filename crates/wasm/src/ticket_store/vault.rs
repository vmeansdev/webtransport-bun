//! Process-local 0-RTT client ticket vault and opaque token encoding.

use super::*;

pub(super) struct ExportedClientTickets {
    pub(super) server_name: ServerName<'static>,
    pub(super) kx_hint: Option<NamedGroup>,
    pub(super) tls13: Vec<rustls_client::Tls13ClientSessionValue>,
}

pub(super) struct ClientTicketVault {
    pub(super) entries: HashMap<[u8; CLIENT_TICKET_TOKEN_LEN], ExportedClientTickets>,
    /// Insertion order for LRU eviction when at capacity.
    pub(super) order: VecDeque<[u8; CLIENT_TICKET_TOKEN_LEN]>,
}

pub(super) fn client_ticket_vault() -> &'static Mutex<ClientTicketVault> {
    static VAULT: OnceLock<Mutex<ClientTicketVault>> = OnceLock::new();
    VAULT.get_or_init(|| {
        Mutex::new(ClientTicketVault {
            entries: HashMap::new(),
            order: VecDeque::new(),
        })
    })
}

pub(super) fn encode_client_ticket_blob(token: &[u8; CLIENT_TICKET_TOKEN_LEN]) -> Vec<u8> {
    let mut out = Vec::with_capacity(CLIENT_TICKET_BLOB_LEN);
    out.extend_from_slice(CLIENT_TICKET_BLOB_MAGIC);
    out.extend_from_slice(token);
    out
}

pub(super) fn parse_client_ticket_blob_token(blob: &[u8]) -> Option<[u8; CLIENT_TICKET_TOKEN_LEN]> {
    if blob.len() != CLIENT_TICKET_BLOB_LEN || &blob[..4] != CLIENT_TICKET_BLOB_MAGIC {
        return None;
    }
    let mut token = [0u8; CLIENT_TICKET_TOKEN_LEN];
    token.copy_from_slice(&blob[4..]);
    Some(token)
}

#[expect(
    clippy::expect_used,
    reason = "E3: getrandom already keyed this client's TLS 1.3 handshake, so failure means the CSPRNG vanished mid-process"
)]
pub(super) fn random_vault_token() -> [u8; CLIENT_TICKET_TOKEN_LEN] {
    let mut token = [0u8; CLIENT_TICKET_TOKEN_LEN];
    // Exception (E3, proposal-p4 4.59): a vault is exported only from a client
    // that completed a TLS 1.3 handshake, whose key shares came from this same
    // getrandom source, so failure here means the CSPRNG vanished mid-process.
    // Expires if a vault can be exported before any handshake.
    getrandom::getrandom(&mut token)
        .expect("getrandom: the CSPRNG that keyed this client's TLS handshake is gone");
    token
}

pub(super) fn client_ticket_vault_put(exported: ExportedClientTickets) -> Vec<u8> {
    let mut vault = client_ticket_vault()
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    while vault.entries.len() >= MAX_CLIENT_TICKET_VAULT_ENTRIES {
        if let Some(old) = vault.order.pop_front() {
            vault.entries.remove(&old);
        } else {
            break;
        }
    }
    let mut token = random_vault_token();
    // Extremely unlikely collision; regenerate rather than overwrite.
    while vault.entries.contains_key(&token) {
        token = random_vault_token();
    }
    vault.order.push_back(token);
    vault.entries.insert(token, exported);
    encode_client_ticket_blob(&token)
}

pub(super) fn client_ticket_vault_restore(
    token: [u8; CLIENT_TICKET_TOKEN_LEN],
    exported: ExportedClientTickets,
) {
    let mut vault = client_ticket_vault()
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if !vault.entries.contains_key(&token) {
        vault.order.push_back(token);
    }
    vault.entries.insert(token, exported);
    while vault.entries.len() > MAX_CLIENT_TICKET_VAULT_ENTRIES {
        if let Some(old) = vault.order.pop_front() {
            if old != token {
                vault.entries.remove(&old);
            } else {
                vault.order.push_back(old);
                break;
            }
        } else {
            break;
        }
    }
}

pub(super) fn client_ticket_vault_take(
    token: &[u8; CLIENT_TICKET_TOKEN_LEN],
) -> Option<ExportedClientTickets> {
    let mut vault = client_ticket_vault()
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let exported = vault.entries.remove(token)?;
    if let Some(idx) = vault.order.iter().position(|t| t == token) {
        vault.order.remove(idx);
    }
    Some(exported)
}

#[cfg(all(test, not(target_arch = "wasm32")))]
pub(super) fn client_ticket_vault_clear_for_test() {
    let mut vault = client_ticket_vault()
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    vault.entries.clear();
    vault.order.clear();
}

#[cfg(all(test, not(target_arch = "wasm32")))]
pub(super) fn client_ticket_vault_len_for_test() -> usize {
    client_ticket_vault()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .entries
        .len()
}
