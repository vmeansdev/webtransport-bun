//! Export/import 0-RTT ticket vault helpers.

use super::shared_cache::MAX_VAULTS;
use super::*;

pub(super) type VaultContents = Vec<(ServerName<'static>, TicketQueue)>;

pub(super) type VaultCache = Mutex<LruMap<String, VaultContents>>;

pub(super) static VAULTS: Lazy<VaultCache> = Lazy::new(|| Mutex::new(LruMap::new(MAX_VAULTS)));
pub(super) static VAULT_COUNTER: AtomicU64 = AtomicU64::new(1);

/// Parsed TLS identity from a client options JSON blob: the cache key, the
/// original CA PEM (needed only on a cache-miss build), and the pins.
pub(super) type ParsedIdentity = (TlsIdentityKey, Option<String>, Vec<[u8; 32]>);

pub(super) fn identity_from_opts_json(
    opts_json: &str,
) -> std::result::Result<ParsedIdentity, String> {
    let opts: serde_json::Value = serde_json::from_str(opts_json)
        .map_err(|e| format!("E_INTERNAL: invalid client options JSON: {}", e))?;
    let tls_opts = opts.get("tls");
    let insecure_skip_verify = tls_opts
        .and_then(|t| t.get("insecureSkipVerify")?.as_bool())
        .unwrap_or(false);
    let ca_pem = tls_opts
        .and_then(|t| t.get("caPem")?.as_str())
        .filter(|s| !s.is_empty())
        .map(String::from);
    let pinned_hashes = crate::client::parse_server_certificate_hashes(&opts)?;
    let key = TlsIdentityKey::new(insecure_skip_verify, ca_pem.as_deref(), &pinned_hashes);
    Ok((key, ca_pem, pinned_hashes))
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

pub(super) fn export_vault_inner(
    opts_json: &str,
    server_name: Option<String>,
) -> std::result::Result<Option<String>, String> {
    let (key, _, _) = identity_from_opts_json(opts_json)?;
    let filter = parse_vault_server_name(server_name)?;
    let Some(store) = existing_store_for_identity(&key) else {
        return Ok(None);
    };
    let contents = store.drain_tickets(filter.as_ref());
    if contents.is_empty() {
        return Ok(None);
    }
    Ok(Some(stash_vault(&VAULTS, contents)))
}

/// Tokens are sequential process-local handles, not secrets: they are only
/// ever presented by code in this process (`importZeroRttVault` reaches
/// `import_vault_inner` straight from the N-API call; there is no network or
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

pub(super) fn import_vault_inner(
    opts_json: &str,
    token: &str,
) -> std::result::Result<bool, String> {
    let (key, ca_pem, pinned_hashes) = identity_from_opts_json(opts_json)?;
    if !holds_vault(&VAULTS, token) {
        return Ok(false);
    }
    // Built before the vault is taken, and outside its lock: a build that
    // fails must not cost the tickets.
    let (_, store) = shared_tls_for_identity(&key, ca_pem.as_deref(), &pinned_hashes)?;
    let Some(contents) = take_vault(&VAULTS, token) else {
        return Ok(false);
    };
    store.absorb(contents);
    Ok(true)
}

/// Drain in-memory 0-RTT tickets for a client identity (optionally one
/// server) into an opaque process-local vault. Returns the vault token, or
/// null when there is nothing to export. Tokens are NOT durable: they refer
/// to live ticket values inside this process and mean nothing after restart.
#[napi]
pub fn export_zero_rtt_vault(
    opts_json: String,
    server_name: Option<String>,
) -> napi::Result<Option<String>> {
    crate::panic_guard::catch_panic(|| {
        export_vault_inner(&opts_json, server_name).map_err(napi::Error::from_reason)
    })
}

/// Import a previously exported vault into a client identity's ticket store.
/// Consumes the token; returns false when the token is unknown or already
/// used.
#[napi]
pub fn import_zero_rtt_vault(opts_json: String, token: String) -> napi::Result<bool> {
    crate::panic_guard::catch_panic(|| {
        import_vault_inner(&opts_json, &token).map_err(napi::Error::from_reason)
    })
}
