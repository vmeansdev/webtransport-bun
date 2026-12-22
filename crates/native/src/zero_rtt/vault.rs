//! Export/import 0-RTT ticket vault helpers.

use super::*;
use crate::client::ClientTrust;

pub(super) type VaultContents = Vec<(ServerName<'static>, TicketQueue)>;

pub(super) type VaultCache = Mutex<LruMap<String, VaultContents>>;

/// Counts for the process, so a token of one engine is unknown to another.
static VAULT_COUNTER: AtomicU64 = AtomicU64::new(1);

fn identity_of(trust: &ClientTrust) -> TlsIdentityKey {
    TlsIdentityKey::new(
        trust.insecure_skip_verify(),
        trust.ca_pem(),
        trust.pinned_hashes(),
    )
}

pub(super) fn parse_vault_server_name(
    server_name: Option<String>,
) -> std::result::Result<Option<ServerName<'static>>, String> {
    server_name
        .filter(|s| !s.is_empty())
        .map(|s| {
            ServerName::try_from(s.clone())
                .map_err(|_| format!("E_INVALID_ARGUMENT: invalid vault serverName: {}", s))
        })
        .transpose()
}

pub(crate) fn export_vault(
    state: &ZeroRttState,
    trust: &ClientTrust,
    server_name: Option<String>,
) -> std::result::Result<Option<String>, String> {
    let filter = parse_vault_server_name(server_name)?;
    let Some(store) = existing_store_for_identity(state, &identity_of(trust)) else {
        return Ok(None);
    };
    let contents = store.drain_tickets(filter.as_ref());
    if contents.is_empty() {
        return Ok(None);
    }
    Ok(Some(stash_vault(&state.vaults, contents)))
}

/// Tokens are sequential process-local handles, not secrets: they are only
/// ever presented by code in this process (`importZeroRttVault` reaches
/// `import_vault` straight from the N-API call; there is no network or
/// IPC path), so guessing one grants nothing a caller could not already do.
pub(super) fn stash_vault(cache: &VaultCache, contents: VaultContents) -> String {
    let token = format!(
        "wt0rtt-vault-{:016x}",
        VAULT_COUNTER.fetch_add(1, Ordering::Relaxed)
    );
    cache
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .insert(token.clone(), contents);
    token
}

fn holds_vault(cache: &VaultCache, token: &str) -> bool {
    cache
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .get(&token.to_owned())
        .is_some()
}

pub(super) fn take_vault(cache: &VaultCache, token: &str) -> Option<VaultContents> {
    cache
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .remove(&token.to_owned())
}

pub(crate) fn import_vault(
    state: &ZeroRttState,
    trust: &ClientTrust,
    token: &str,
) -> std::result::Result<bool, String> {
    if !holds_vault(&state.vaults, token) {
        return Ok(false);
    }
    // Built before the vault is taken, and outside its lock: a build that
    // fails must not cost the tickets.
    let (_, store) = shared_tls_for_identity(
        state,
        &identity_of(trust),
        trust.ca_pem(),
        trust.pinned_hashes(),
    )?;
    let Some(contents) = take_vault(&state.vaults, token) else {
        return Ok(false);
    };
    store.absorb(contents);
    Ok(true)
}
