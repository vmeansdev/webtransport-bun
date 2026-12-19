//! Session lifecycle event types and close-info extraction helpers.

/// Data passed to on_session callback when a session is accepted.
#[derive(Clone, Debug)]
pub struct SessionAccepted {
    pub id: String,
    pub peer_ip: String,
    pub peer_port: u32,
}

/// Session lifecycle event: accepted or closed.
#[derive(Clone, Debug)]
pub enum SessionEvent {
    Accepted(SessionAccepted),
    Closed {
        id: String,
        code: Option<u32>,
        reason: Option<String>,
    },
}

/// Structured log event forwarded to JS log callback.
#[derive(Clone, Debug)]
pub struct LogEvent {
    pub(crate) level: crate::LogLevel,
    pub msg: String,
    pub session_id: Option<String>,
    pub peer_ip: Option<String>,
    pub peer_port: Option<u32>,
}

/// Well-known close codes for stable error semantics (AGENTS.md).
pub(crate) const IDLE_TIMEOUT_CLOSE_CODE: u32 = 3990;
pub(crate) const LIMIT_EXCEEDED_CLOSE_CODE: u32 = 3992;
/// A session this server ended itself while shutting down. Distinct from an
/// application close so the app — and the reaped-vs-lost counters — can tell
/// "we took this session down" from "we lost it".
pub const SERVER_CLOSING_CLOSE_CODE: u32 = 3993;
/// Close reason paired with [`SERVER_CLOSING_CLOSE_CODE`].
pub const SERVER_CLOSING_CLOSE_REASON: &str = "E_SERVER_CLOSING";

/// Extract (code, reason) from ConnectionError for CloseInfo.
pub(crate) fn extract_close_info(
    err: &wtransport::error::ConnectionError,
) -> (Option<u32>, Option<String>) {
    match err {
        wtransport::error::ConnectionError::ApplicationClosed(close) => {
            let code = close.code().into_inner() as u32;
            let reason_bytes = close.reason();
            let reason = if reason_bytes.is_empty() {
                None
            } else {
                Some(String::from_utf8_lossy(reason_bytes).to_string())
            };
            (Some(code), reason)
        }
        wtransport::error::ConnectionError::TimedOut => (
            Some(IDLE_TIMEOUT_CLOSE_CODE),
            Some("E_SESSION_IDLE_TIMEOUT".to_string()),
        ),
        _ => (None, None),
    }
}

/// Close details for a session whose peer ended it, which `closed()` cannot give.
///
/// A peer that ends a session sends a `CLOSE_WEBTRANSPORT_SESSION` capsule and
/// only then closes the QUIC connection, with `H3_NO_ERROR` — a code about the
/// transport that says nothing about the session. The capsule's code and reason
/// reach us on the session operations instead, so ask one of those and fall back
/// to the transport error for every other way a connection can end.
///
/// Bounded: on an already-closed connection the operation returns its error
/// immediately, and the deadline only caps the case where datagrams the peer
/// sent before closing are still queued ahead of it.
pub(crate) async fn resolve_close_info(
    conn: &wtransport::Connection,
    transport_err: &wtransport::error::ConnectionError,
) -> (Option<u32>, Option<String>) {
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_millis(50);
    while let Ok(res) = tokio::time::timeout_at(deadline, conn.receive_datagram()).await {
        match res {
            // A datagram left over on a session that is already gone.
            Ok(_) => continue,
            Err(op_err @ wtransport::error::ConnectionError::ApplicationClosed(_)) => {
                return extract_close_info(&op_err);
            }
            Err(_) => break,
        }
    }
    extract_close_info(transport_err)
}
