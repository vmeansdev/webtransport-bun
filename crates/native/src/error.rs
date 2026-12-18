//! Native error definitions and conversion utilities.

use std::fmt;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WtCode {
    EInvalidArgument,
    EUnsupportedArgument,
    ETls,
    EHandshakeTimeout,
    ESessionClosed,
    ESessionIdleTimeout,
    EStreamReset,
    EStopSending,
    EQueueFull,
    EBackpressureTimeout,
    ELimitExceeded,
    ERateLimited,
    EInternal,
}

impl WtCode {
    fn as_str(self) -> &'static str {
        match self {
            Self::EInvalidArgument => "E_INVALID_ARGUMENT",
            Self::EUnsupportedArgument => "E_UNSUPPORTED_ARGUMENT",
            Self::ETls => "E_TLS",
            Self::EHandshakeTimeout => "E_HANDSHAKE_TIMEOUT",
            Self::ESessionClosed => "E_SESSION_CLOSED",
            Self::ESessionIdleTimeout => "E_SESSION_IDLE_TIMEOUT",
            Self::EStreamReset => "E_STREAM_RESET",
            Self::EStopSending => "E_STOP_SENDING",
            Self::EQueueFull => "E_QUEUE_FULL",
            Self::EBackpressureTimeout => "E_BACKPRESSURE_TIMEOUT",
            Self::ELimitExceeded => "E_LIMIT_EXCEEDED",
            Self::ERateLimited => "E_RATE_LIMITED",
            Self::EInternal => "E_INTERNAL",
        }
    }

    fn parse(message: &str) -> Option<Self> {
        for code in Self::ALL {
            let marker = code.as_str();
            if message == marker {
                return Some(code);
            }
            if let Some(suffix) = message.strip_prefix(marker) {
                if suffix.starts_with(':') {
                    return Some(code);
                }
            }
        }
        None
    }

    const ALL: [WtCode; 13] = [
        WtCode::EInvalidArgument,
        WtCode::EUnsupportedArgument,
        WtCode::ETls,
        WtCode::EHandshakeTimeout,
        WtCode::ESessionClosed,
        WtCode::ESessionIdleTimeout,
        WtCode::EStreamReset,
        WtCode::EStopSending,
        WtCode::EQueueFull,
        WtCode::EBackpressureTimeout,
        WtCode::ELimitExceeded,
        WtCode::ERateLimited,
        WtCode::EInternal,
    ];

    fn is_wrapper(self) -> bool {
        matches!(self, Self::ESessionClosed | Self::EInternal)
    }
}

/// The code the TypeScript layer assigns a mapped message
/// (`extractMessageErrorCode`): the leading code, unless that is a wrapper
/// (`E_SESSION_CLOSED`, `E_INTERNAL`) around a more specific code later in
/// the message, as in `E_SESSION_CLOSED: connection closed by peer:
/// E_LIMIT_EXCEEDED (code 3992)`.
pub(crate) fn caller_visible_code(message: &str) -> &'static str {
    let tokens: Vec<WtCode> = message
        .split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
        .filter_map(|token| WtCode::ALL.into_iter().find(|c| c.as_str() == token))
        .collect();
    let causal = tokens.iter().rev().copied().find(|c| !c.is_wrapper());
    let code = match WtCode::parse(message) {
        Some(start) if start.is_wrapper() => causal.unwrap_or(start),
        Some(start) => start,
        None => causal
            .or_else(|| tokens.first().copied())
            .unwrap_or(WtCode::EInternal),
    };
    code.as_str()
}

#[derive(Debug, Clone)]
pub struct WtError {
    pub code: WtCode,
    pub detail: String,
}

const INTERNAL_MESSAGE_PREFIX: &str = "codeless: ";

impl WtError {
    pub fn new(code: WtCode, detail: String) -> Self {
        Self { code, detail }
    }

    pub fn from_detail(detail: String) -> Self {
        let code = WtCode::parse(&detail).unwrap_or(WtCode::EInternal);
        let detail = if code == WtCode::EInternal {
            format!("{INTERNAL_MESSAGE_PREFIX}{detail}")
        } else {
            detail
        };
        Self::new(code, detail)
    }

    pub fn with_code(code: WtCode, detail: String) -> Self {
        let detail = if code == WtCode::EInternal && !detail.starts_with(INTERNAL_MESSAGE_PREFIX) {
            format!("{INTERNAL_MESSAGE_PREFIX}{detail}")
        } else {
            detail
        };
        Self::new(code, detail)
    }
}

impl WtError {
    /// The `E_CODE: detail` wire message, or the bare code when the detail is
    /// the code itself (`E_CODE`, never `E_CODE: E_CODE`).
    fn napi_message(&self) -> String {
        self.to_string()
    }
}

impl fmt::Display for WtError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let code = self.code.as_str();
        if self.detail == code {
            f.write_str(code)
        } else {
            write!(f, "{}: {}", code, self.detail)
        }
    }
}

pub type WtResult<T> = std::result::Result<T, napi::Error>;

impl From<WtError> for napi::Error {
    fn from(err: WtError) -> Self {
        // Sync napi entrypoints require `Error` (Status), not `Error<String>`.
        // Preserve `E_CODE: detail` so JS classification stays message-stable.
        napi::Error::from_reason(err.napi_message())
    }
}

pub fn from_reason(detail: impl std::fmt::Display) -> napi::Error {
    WtError::from_detail(detail.to_string()).into()
}

/// A bare `&'static` code as the whole message, skipping the parse walk.
pub fn from_static_code(code: &'static str) -> napi::Error {
    debug_assert!(WtCode::parse(code).is_some(), "unknown wire code {code}");
    napi::Error::from_reason(code)
}

pub fn from_code(code: WtCode, detail: impl std::fmt::Display) -> napi::Error {
    WtError::with_code(code, detail.to_string()).into()
}

fn contains_ignore_ascii_case(haystack: &str, needle: &str) -> bool {
    let h = haystack.as_bytes();
    let n = needle.as_bytes();
    if n.is_empty() || h.len() < n.len() {
        return n.is_empty();
    }
    h.windows(n.len()).any(|w| w.eq_ignore_ascii_case(n))
}

/// Status prefix `napi::Error`'s `Display` puts in front of the reason.
const NAPI_STATUS_PREFIX: &str = "GenericFailure, ";

/// The final wire message for an upstream error, without the intermediate
/// lowercase copy or double `Display` pass.
///
/// Safe to apply to a message that was already mapped: one that starts with a
/// known `E_*` code (after an optional napi status prefix) is returned as is,
/// so a second pass never nests prefixes or turns it into a codeless error.
pub fn upstream_error_message(detail: impl std::fmt::Display) -> String {
    let detail = detail.to_string();
    let detail = match detail.strip_prefix(NAPI_STATUS_PREFIX) {
        Some(rest) => rest.to_string(),
        None => detail,
    };
    if let Some(code) = WtCode::parse(&detail) {
        if detail != code.as_str() {
            return detail;
        }
    }
    // Exception (E2): foreign errors are classified by substring, so a DNS
    // failure whose OS text says "connection timed out" reports
    // E_SESSION_IDLE_TIMEOUT. Classifying wtransport's ConnectingError by
    // variant would change the shipped code of such errors; the maintainer
    // kept the text rules (proposal-p4 4.3, 2026-12-18). Expires if an
    // application depends on the code of a DNS or URL connect failure.
    let err = if contains_ignore_ascii_case(&detail, "connection timed out") {
        WtError::with_code(WtCode::ESessionIdleTimeout, detail)
    } else if contains_ignore_ascii_case(&detail, "connection locally closed")
        || contains_ignore_ascii_case(&detail, "connection closed by peer")
    {
        WtError::with_code(WtCode::ESessionClosed, detail)
    } else {
        WtError::from_detail(detail)
    };
    err.napi_message()
}

pub fn from_upstream_error(detail: impl std::fmt::Display) -> napi::Error {
    napi::Error::from_reason(upstream_error_message(detail))
}

/// Wire message for a failed connection operation, mapped from the typed
/// error: idle timeout, local close and peer application close are session
/// ends with their own codes; anything else is an unexpected transport
/// failure.
pub fn connection_error_message(err: &wtransport::error::ConnectionError) -> String {
    WtError::with_code(connection_error_code(err), err.to_string()).napi_message()
}

fn connection_error_code(err: &wtransport::error::ConnectionError) -> WtCode {
    use wtransport::error::ConnectionError as C;
    match err {
        C::TimedOut => WtCode::ESessionIdleTimeout,
        C::LocallyClosed | C::ApplicationClosed(_) => WtCode::ESessionClosed,
        _ => WtCode::EInternal,
    }
}

/// Why no peer stream was accepted: the session ended (closed locally, by
/// the peer, or idled out), which ends the accept loop quietly, or the
/// connection failed, which the caller hears about.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AcceptRefusal {
    Ended,
    Failed(String),
}

impl AcceptRefusal {
    pub fn from_connection(err: &wtransport::error::ConnectionError) -> Self {
        match connection_error_code(err) {
            WtCode::ESessionClosed | WtCode::ESessionIdleTimeout => Self::Ended,
            WtCode::EInvalidArgument
            | WtCode::EUnsupportedArgument
            | WtCode::ETls
            | WtCode::EHandshakeTimeout
            | WtCode::EStreamReset
            | WtCode::EStopSending
            | WtCode::EQueueFull
            | WtCode::EBackpressureTimeout
            | WtCode::ELimitExceeded
            | WtCode::ERateLimited
            | WtCode::EInternal => Self::Failed(connection_error_message(err)),
        }
    }
}

/// Wire message for a stream that could not be opened: `NotConnected` means
/// the session already ended; a refused stream is a transport-level refusal.
pub fn stream_opening_error_message(err: &wtransport::error::StreamOpeningError) -> String {
    use wtransport::error::StreamOpeningError as S;
    let code = match err {
        S::NotConnected => WtCode::ESessionClosed,
        S::Refused => WtCode::ELimitExceeded,
    };
    WtError::with_code(code, err.to_string()).napi_message()
}

/// Detail of the refusal of a stream open the peer has given no QUIC stream
/// credit for. JS reads it to wait for the peer rather than for a local slot.
pub const PEER_STREAM_CREDIT_DETAIL: &str = "no stream credit from the peer";

/// Wire message for a stream open refused for lack of peer stream credit.
pub fn peer_stream_credit_message() -> String {
    WtError::with_code(
        WtCode::ELimitExceeded,
        PEER_STREAM_CREDIT_DETAIL.to_string(),
    )
    .napi_message()
}

#[cfg(test)]
#[path = "error_tests.rs"]
mod tests;
