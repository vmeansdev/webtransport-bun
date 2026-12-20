//! The connect options JSON and the client limits read from it.

use super::{DEFAULT_CLIENT_IDLE_TIMEOUT_MS, DEFAULT_HANDSHAKE_TIMEOUT_MS};

/// The connect options JSON, parsed once for every reader.
pub(super) fn parse_client_options(
    opts_json: &str,
) -> std::result::Result<serde_json::Value, String> {
    serde_json::from_str(opts_json)
        .map_err(|e| format!("E_INTERNAL: invalid client options JSON: {}", e))
}

/// A client's validated `limits` and its connect timeouts.
#[derive(Clone, Debug)]
pub(super) struct ClientLimits {
    pub(super) limits: crate::limits::Limits,
    pub(super) timeouts: ClientTimeouts,
}

/// The three timeouts a connect uses. They come from the same `limits`
/// fields as the server's but with client defaults: idle 30 s, keep-alive
/// idle/3 when absent, and an explicit 0 keep-alive kept as 0 (disabled),
/// which `Limits` cannot tell from absent.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct ClientTimeouts {
    pub(super) handshake_ms: u64,
    pub(super) idle_ms: u64,
    pub(super) keep_alive_ms: u64,
}

impl ClientTimeouts {
    /// Reads a `limits` object `Limits::from_value` accepted (or none), so
    /// each present field is already an integer within its range.
    fn from_validated(limits: Option<&serde_json::Value>) -> Self {
        let field = |key: &str| limits.and_then(|l| l.get(key)?.as_u64());
        let idle_ms = field("idleTimeoutMs").unwrap_or(DEFAULT_CLIENT_IDLE_TIMEOUT_MS);
        Self {
            handshake_ms: field("handshakeTimeoutMs").unwrap_or(DEFAULT_HANDSHAKE_TIMEOUT_MS),
            idle_ms,
            // Idle/3 keeps a live-but-quiet connection up through two lost
            // pings while a dead path still times out.
            keep_alive_ms: field("keepAliveIntervalMs").unwrap_or(idle_ms / 3),
        }
    }
}

pub(super) fn parse_client_limits(
    opts: &serde_json::Value,
) -> std::result::Result<ClientLimits, String> {
    let limits = opts.get("limits").map_or_else(
        || Ok(crate::limits::Limits::default()),
        crate::limits::Limits::from_value,
    )?;
    Ok(ClientLimits {
        limits,
        timeouts: ClientTimeouts::from_validated(opts.get("limits")),
    })
}
