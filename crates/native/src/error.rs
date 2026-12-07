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
        let detail = match code {
            WtCode::EInternal => format!("{INTERNAL_MESSAGE_PREFIX}{detail}"),
            _ => detail,
        };
        Self::new(code, detail)
    }

    pub fn with_code(code: WtCode, detail: String) -> Self {
        let detail = match code {
            WtCode::EInternal => {
                if detail.starts_with(INTERNAL_MESSAGE_PREFIX) {
                    detail
                } else {
                    format!("{INTERNAL_MESSAGE_PREFIX}{detail}")
                }
            }
            _ => detail,
        };
        Self::new(code, detail)
    }
}

impl WtError {
    /// The `E_CODE: detail` wire message, built in one exact-size allocation.
    fn napi_message(&self) -> String {
        let code = self.code.as_str();
        let mut msg = String::with_capacity(code.len() + 2 + self.detail.len());
        msg.push_str(code);
        msg.push_str(": ");
        msg.push_str(&self.detail);
        msg
    }
}

impl fmt::Display for WtError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.code.as_str(), self.detail)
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

/// A bare `&'static` code as the whole detail (`E_CODE: E_CODE`), skipping the
/// parse walk and building the message in one allocation.
pub fn from_static_code(code: &'static str) -> napi::Error {
    debug_assert!(WtCode::parse(code).is_some(), "unknown wire code {code}");
    let mut msg = String::with_capacity(code.len() * 2 + 2);
    msg.push_str(code);
    msg.push_str(": ");
    msg.push_str(code);
    napi::Error::from_reason(msg)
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
    use wtransport::error::ConnectionError as C;
    let code = match err {
        C::TimedOut => WtCode::ESessionIdleTimeout,
        C::LocallyClosed | C::ApplicationClosed(_) => WtCode::ESessionClosed,
        _ => WtCode::EInternal,
    };
    WtError::with_code(code, err.to_string()).napi_message()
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

/// True when a mapped message reports the session having ended (closed
/// locally, by the peer, or idled out) rather than a failure of the call.
pub fn is_session_end_message(message: &str) -> bool {
    matches!(
        WtCode::parse(message),
        Some(WtCode::ESessionClosed | WtCode::ESessionIdleTimeout)
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use wtransport::error::{ConnectionError, StreamOpeningError};

    fn assert_clean(msg: &str) {
        assert!(!msg.contains("GenericFailure"), "{msg}");
        let detail = &msg[msg.find(": ").expect("code prefix") + 2..];
        assert!(WtCode::parse(detail).is_none(), "nested code in {msg}");
        assert!(msg.matches("codeless").count() <= 1, "{msg}");
    }

    #[test]
    fn the_caller_visible_code_looks_through_a_wrapper_to_its_cause() {
        assert_eq!(
            caller_visible_code(
                "E_SESSION_CLOSED: connection closed by peer: E_LIMIT_EXCEEDED (code 3992)"
            ),
            "E_LIMIT_EXCEEDED"
        );
        assert_eq!(
            caller_visible_code("E_TLS: TLS handshake failed: E_SESSION_CLOSED"),
            "E_TLS"
        );
        assert_eq!(
            caller_visible_code("E_SESSION_CLOSED: connection closed by peer"),
            "E_SESSION_CLOSED"
        );
        assert_eq!(
            caller_visible_code("E_HANDSHAKE_TIMEOUT"),
            "E_HANDSHAKE_TIMEOUT"
        );
        assert_eq!(
            caller_visible_code("socket gone, E_RATE_LIMITED"),
            "E_RATE_LIMITED"
        );
        assert_eq!(caller_visible_code("E_NOT_A_CODE: x"), "E_INTERNAL");
        assert_eq!(caller_visible_code(""), "E_INTERNAL");
    }

    #[test]
    fn timed_out_connection_is_an_idle_timeout() {
        let msg = connection_error_message(&ConnectionError::TimedOut);
        assert!(msg.starts_with("E_SESSION_IDLE_TIMEOUT: "), "{msg}");
        assert!(is_session_end_message(&msg));
        assert_clean(&msg);
    }

    #[test]
    fn locally_closed_connection_is_session_closed() {
        let msg = connection_error_message(&ConnectionError::LocallyClosed);
        assert!(msg.starts_with("E_SESSION_CLOSED: "), "{msg}");
        assert!(is_session_end_message(&msg));
        assert_clean(&msg);
    }

    #[test]
    fn unexpected_connection_failure_is_one_clean_internal_error() {
        let msg = connection_error_message(&ConnectionError::CidsExhausted);
        assert_eq!(msg, "E_INTERNAL: codeless: CIDs exhausted");
        assert!(!is_session_end_message(&msg));
    }

    #[test]
    fn stream_opening_errors_map_to_stable_codes() {
        let closed = stream_opening_error_message(&StreamOpeningError::NotConnected);
        assert!(closed.starts_with("E_SESSION_CLOSED: "), "{closed}");
        let refused = stream_opening_error_message(&StreamOpeningError::Refused);
        assert!(refused.starts_with("E_LIMIT_EXCEEDED: "), "{refused}");
        assert_clean(&closed);
        assert_clean(&refused);
    }

    #[test]
    fn string_inputs_map_to_the_same_codes() {
        let cases = [
            (
                "connection timed out",
                "E_SESSION_IDLE_TIMEOUT: connection timed out",
            ),
            (
                "connection locally closed",
                "E_SESSION_CLOSED: connection locally closed",
            ),
            (
                "connection closed by peer: code 7",
                "E_SESSION_CLOSED: connection closed by peer: code 7",
            ),
            ("E_LIMIT_EXCEEDED", "E_LIMIT_EXCEEDED: E_LIMIT_EXCEEDED"),
            ("something odd", "E_INTERNAL: codeless: something odd"),
        ];
        for (input, expected) in cases {
            assert_eq!(upstream_error_message(input), expected);
        }
    }

    #[test]
    fn mapping_is_idempotent_and_strips_a_status_prefix() {
        for input in [
            "connection timed out",
            "connection locally closed",
            "connection closed by peer: x",
            "E_LIMIT_EXCEEDED",
            "something odd",
        ] {
            let once = upstream_error_message(input);
            assert_eq!(upstream_error_message(&once), once, "input {input}");
            let prefixed = format!("GenericFailure, {once}");
            assert_eq!(upstream_error_message(prefixed), once, "input {input}");
        }
    }

    #[test]
    fn mapped_messages_are_never_reclassified_as_codeless() {
        let mapped = connection_error_message(&ConnectionError::TimedOut);
        let again = upstream_error_message(&mapped);
        assert_eq!(again, mapped);
        assert!(!again.contains("codeless"));
    }

    #[test]
    fn session_end_detection_only_matches_session_codes() {
        assert!(is_session_end_message("E_SESSION_CLOSED"));
        assert!(is_session_end_message("E_SESSION_IDLE_TIMEOUT: x"));
        assert!(!is_session_end_message("E_LIMIT_EXCEEDED"));
        assert!(!is_session_end_message("E_INTERNAL: codeless: x"));
    }
}
