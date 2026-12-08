//! Process-local 0-RTT ticket store and SNI certificate entry parsing.

use super::*;

/// Opt-in process-local shared ticket store for Bun loopback client+server
/// (`shareProcess0RttTicketStore: true`). Default is per-endpoint isolation.
pub(super) fn shared_0rtt_ticket_store() -> Arc<InMemoryTicketStore> {
    static STORE: OnceLock<Arc<InMemoryTicketStore>> = OnceLock::new();
    STORE
        .get_or_init(|| Arc::new(InMemoryTicketStore::new(256)))
        .clone()
}

/// TLS SNI / ticket-store key from a WebTransport authority.
///
/// Strips a trailing `:port` (including bracketed IPv6). Quinn `connect` and
/// ticket hydrate/dump must use the same host so 0-RTT tickets key correctly
/// for non-localhost authorities.
pub(crate) fn tls_server_name_from_authority(authority: &str) -> Option<String> {
    let authority = authority.trim();
    if authority.is_empty() {
        return None;
    }
    let host = if let Some(rest) = authority.strip_prefix('[') {
        match rest.find(']') {
            Some(end) => &rest[..end],
            None => authority,
        }
    } else if let Some((h, port)) = authority.rsplit_once(':') {
        if !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit()) {
            h
        } else {
            authority
        }
    } else {
        authority
    };
    let host = host.trim();
    if host.is_empty() {
        None
    } else {
        Some(host.to_string())
    }
}

#[cfg(test)]
pub(crate) fn shared_0rtt_client_ticket_count(server_name: &str) -> usize {
    let Some(host) = tls_server_name_from_authority(server_name) else {
        return 0;
    };
    shared_0rtt_ticket_store().client_ticket_count(&host)
}

pub(super) fn ticket_store_for_0rtt(share_process: bool) -> Arc<InMemoryTicketStore> {
    if share_process {
        shared_0rtt_ticket_store()
    } else {
        Arc::new(InMemoryTicketStore::new(256))
    }
}

/// Process-shared quinn [`ClientConfig`] for `shareProcess0RttTicketStore`.
/// Reusing the same config (not only the ticket store) is required for a fresh
/// endpoint to offer 0-RTT from tickets minted by a prior endpoint.
pub(super) fn shared_0rtt_accept_any_client_config() -> Result<ClientConfig, String> {
    static CFG: OnceLock<ClientConfig> = OnceLock::new();
    if let Some(cfg) = CFG.get() {
        return Ok(cfg.clone());
    }
    let mut crypto = match spike::client_crypto() {
        Ok(crypto) => crypto,
        Err(error) => return Err(format!("E_INTERNAL: client crypto config: {error}")),
    };
    configure_client_early_data(&mut crypto, true, shared_0rtt_ticket_store());
    let qcc = match quinn_proto::crypto::rustls::QuicClientConfig::try_from(crypto) {
        Ok(qcc) => qcc,
        Err(error) => return Err(format!("E_INTERNAL: invalid QUIC client config: {error}")),
    };
    let mut client_config = ClientConfig::new(Arc::new(qcc));
    let mut tc = quinn_proto::TransportConfig::default();
    let idle = match IdleTimeout::try_from(std::time::Duration::from_millis(30_000)) {
        Ok(idle) => idle,
        Err(_) => return Err("E_INTERNAL: shared 0-RTT idle timeout".into()),
    };
    tc.max_idle_timeout(Some(idle));
    tc.keep_alive_interval(Some(std::time::Duration::from_millis(
        KEEP_ALIVE_INTERVAL_MS,
    )));
    CongestionControlMode::Default.apply(&mut tc);
    client_config.transport_config(Arc::new(tc));
    let _ = CFG.set(client_config.clone());
    Ok(client_config)
}

pub(super) fn parse_sni_entries(
    value: Option<&serde_json::Value>,
) -> Result<Vec<(String, std::sync::Arc<rustls::sign::CertifiedKey>)>, String> {
    let entries = match value {
        None | Some(serde_json::Value::Null) => return Ok(Vec::new()),
        Some(serde_json::Value::Array(entries)) => entries,
        Some(_) => return Err("E_INVALID_ARGUMENT: sni entries must be an array".into()),
    };
    if entries.len() > crate::server_tls::MAX_SNI_ENTRIES {
        return Err(format!(
            "E_LIMIT_EXCEEDED: sni map exceeds the {} entry cap",
            crate::server_tls::MAX_SNI_ENTRIES
        ));
    }
    let mut mapped = Vec::with_capacity(entries.len());
    let mut batch = crate::server_tls::SniNameBatch::new();
    for entry in entries {
        let name = entry
            .get("serverName")
            .and_then(|v| v.as_str())
            .ok_or_else(|| "E_INVALID_ARGUMENT: sni.serverName missing".to_string())?;
        // Name first (bad name, then duplicate), then material, as native does.
        let normalized = batch.admit(name)?;
        let cert = entry
            .get("certPem")
            .and_then(|v| v.as_str())
            .ok_or_else(|| "E_INVALID_ARGUMENT: sni.certPem missing".to_string())?;
        let key = entry
            .get("keyPem")
            .and_then(|v| v.as_str())
            .ok_or_else(|| "E_INVALID_ARGUMENT: sni.keyPem missing".to_string())?;
        let ck = crate::server_tls::certified_key_from_pem(cert, key)?;
        mapped.push((normalized, ck));
    }
    Ok(mapped)
}
