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

/// Whether an endpoint offers or accepts 0-RTT, and whose ticket store backs it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ZeroRttMode {
    #[default]
    Off,
    /// 0-RTT with a ticket store of the endpoint's own.
    Private,
    /// 0-RTT with the process-shared ticket store (loopback only).
    SharedProcess,
}

/// Why `shareProcess0RttTicketStore` without `enable0Rtt` is refused: it only
/// chooses where 0-RTT tickets live, so it would change nothing. The same text
/// as the JavaScript facade's refusal.
pub const SHARE_WITHOUT_0RTT: &str = "shareProcess0RttTicketStore requires enable0Rtt: true";

impl ZeroRttMode {
    /// The mode the JavaScript `enable0Rtt` and `shareProcess0RttTicketStore`
    /// flags name, refusing the pair that would be a silent no-op.
    pub fn from_flags(
        enable_0rtt: bool,
        share_process_ticket_store: bool,
    ) -> Result<Self, &'static str> {
        match (enable_0rtt, share_process_ticket_store) {
            (false, false) => Ok(Self::Off),
            (false, true) => Err(SHARE_WITHOUT_0RTT),
            (true, false) => Ok(Self::Private),
            (true, true) => Ok(Self::SharedProcess),
        }
    }
}

/// The ticket store `mode` uses, or `None` when 0-RTT is off.
pub(super) fn ticket_store_for_0rtt(mode: ZeroRttMode) -> Option<Arc<InMemoryTicketStore>> {
    match mode {
        ZeroRttMode::Off => None,
        ZeroRttMode::Private => Some(Arc::new(InMemoryTicketStore::new(256))),
        ZeroRttMode::SharedProcess => Some(shared_0rtt_ticket_store()),
    }
}

/// Process-shared client crypto for `shareProcess0RttTicketStore`. A fresh
/// endpoint offers 0-RTT from tickets a prior endpoint minted only with the
/// same crypto config (rustls resumes only into a compatible config), so it is
/// shared; the transport is each endpoint's own, built from its limits.
pub(super) fn shared_0rtt_accept_any_client_crypto(
) -> Result<Arc<quinn_proto::crypto::rustls::QuicClientConfig>, String> {
    static CRYPTO: OnceLock<Arc<quinn_proto::crypto::rustls::QuicClientConfig>> = OnceLock::new();
    if let Some(crypto) = CRYPTO.get() {
        return Ok(Arc::clone(crypto));
    }
    let mut crypto = match spike::client_crypto() {
        Ok(crypto) => crypto,
        Err(error) => return Err(format!("E_INTERNAL: client crypto config: {error}")),
    };
    configure_client_early_data(&mut crypto, Some(shared_0rtt_ticket_store()));
    let qcc = match quinn_proto::crypto::rustls::QuicClientConfig::try_from(crypto) {
        Ok(qcc) => qcc,
        Err(error) => return Err(format!("E_INTERNAL: invalid QUIC client config: {error}")),
    };
    Ok(Arc::clone(CRYPTO.get_or_init(|| Arc::new(qcc))))
}

pub(super) fn parse_sni_entries(
    value: Option<&serde_json::Value>,
) -> Result<
    Vec<(
        crate::server_tls::SniName,
        std::sync::Arc<rustls::sign::CertifiedKey>,
    )>,
    String,
> {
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
