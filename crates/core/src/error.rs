//! Native error definitions and conversion utilities.

use std::fmt;

mod code;

pub use code::WtCode;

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
    /// The detail is the whole message; see [`Self::exact`].
    exact: bool,
}

const INTERNAL_MESSAGE_PREFIX: &str = "codeless: ";

impl WtError {
    pub fn new(code: WtCode, detail: String) -> Self {
        Self {
            code,
            detail,
            exact: false,
        }
    }

    pub fn from_detail(detail: String) -> Self {
        let code = WtCode::parse(&detail).unwrap_or(WtCode::EInternal);
        let detail = if code.is_codeless() {
            format!("{INTERNAL_MESSAGE_PREFIX}{detail}")
        } else {
            detail
        };
        Self::new(code, detail)
    }

    pub fn with_code(code: WtCode, detail: String) -> Self {
        let detail = if code.is_codeless() && !detail.starts_with(INTERNAL_MESSAGE_PREFIX) {
            format!("{INTERNAL_MESSAGE_PREFIX}{detail}")
        } else {
            detail
        };
        Self::new(code, detail)
    }

    /// The code alone as the whole message, as in `E_HANDSHAKE_TIMEOUT`.
    pub fn bare(code: WtCode) -> Self {
        Self::new(code, code.as_str().to_string())
    }

    /// Our own `E_CODE: detail` text crossing back into a value: the boundary
    /// where helpers that still return wire text meet the typed chain. A
    /// leading code is kept as the code and the rest as the detail, so the
    /// message prints back unchanged; text without one is [`Self::foreign`].
    ///
    /// Two spellings no producer emits do not round-trip: `E_CODE:x` (no
    /// space) and `E_CODE: E_CODE`.
    pub fn from_wire(text: String) -> Self {
        Self::leading(&text).unwrap_or_else(|| Self::foreign(text))
    }

    /// A message to report exactly as written. A leading code is kept as the
    /// code. Text without one, such as the experimental `E_SINK_*` codes that
    /// are not in [`WtCode`], reads as `E_INTERNAL` and still prints as is.
    pub fn exact(text: impl Into<String>) -> Self {
        let text = text.into();
        Self {
            code: WtCode::parse(&text).unwrap_or(WtCode::EInternal),
            detail: text,
            exact: true,
        }
    }

    /// An error from outside the addon (wtransport, the OS, napi), classified
    /// by its text: an optional napi status prefix is dropped, a leading code
    /// is kept, then the substring rules below, then codeless `E_INTERNAL`.
    pub fn foreign(detail: String) -> Self {
        let detail = match detail.strip_prefix(NAPI_STATUS_PREFIX) {
            Some(rest) => rest.to_string(),
            None => detail,
        };
        if let Some(err) = Self::leading(&detail) {
            return err;
        }
        // Exception (E2): foreign errors are classified by substring, so a DNS
        // failure whose OS text says "connection timed out" reports
        // E_SESSION_IDLE_TIMEOUT. Classifying wtransport's ConnectingError by
        // variant would change the shipped code of such errors; the maintainer
        // kept the text rules (proposal-p4 4.3, 2026-12-18). Expires if an
        // application depends on the code of a DNS or URL connect failure.
        if contains_ignore_ascii_case(&detail, "connection timed out") {
            Self::with_code(WtCode::ESessionIdleTimeout, detail)
        } else if contains_ignore_ascii_case(&detail, "connection locally closed")
            || contains_ignore_ascii_case(&detail, "connection closed by peer")
        {
            Self::with_code(WtCode::ESessionClosed, detail)
        } else {
            Self::from_detail(detail)
        }
    }

    fn leading(text: &str) -> Option<Self> {
        let code = WtCode::parse(text)?;
        if text == code.as_str() {
            return Some(Self::bare(code));
        }
        let rest = text[code.as_str().len()..].strip_prefix(": ")?;
        Some(Self::new(code, rest.to_string()))
    }
}

/// Prints the `E_CODE: detail` wire message, or the bare code when the detail
/// is the code itself (`E_CODE`, never `E_CODE: E_CODE`).
impl fmt::Display for WtError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let code = self.code.as_str();
        if self.exact || self.detail == code {
            f.write_str(&self.detail)
        } else {
            write!(f, "{}: {}", code, self.detail)
        }
    }
}

pub type WtResult<T> = std::result::Result<T, WtError>;

impl std::error::Error for WtError {}

pub fn from_reason(detail: impl std::fmt::Display) -> WtError {
    WtError::from_detail(detail.to_string())
}

/// A bare `&'static` code as the whole message, skipping the parse walk.
pub fn from_static_code(code: &'static str) -> WtError {
    debug_assert!(WtCode::parse(code).is_some(), "unknown wire code {code}");
    WtError::exact(code)
}

pub fn from_code(code: WtCode, detail: impl std::fmt::Display) -> WtError {
    WtError::with_code(code, detail.to_string())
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

/// The final wire message for an upstream error: [`WtError::foreign`] printed.
///
/// Safe to apply to a message that was already mapped: one that starts with a
/// known `E_*` code (after an optional napi status prefix) prints back as is,
/// so a second pass never nests prefixes or turns it into a codeless error.
pub fn upstream_error_message(detail: impl std::fmt::Display) -> String {
    WtError::foreign(detail.to_string()).to_string()
}

pub fn from_upstream_error(detail: impl std::fmt::Display) -> WtError {
    WtError::foreign(detail.to_string())
}

/// Wire message for a failed connection operation, mapped from the typed
/// error: idle timeout, local close and peer application close are session
/// ends with their own codes; anything else is an unexpected transport
/// failure.
pub fn connection_error_message(err: &wtransport::error::ConnectionError) -> String {
    connection_error(err).to_string()
}

/// [`connection_error_message`] as a value.
pub fn connection_error(err: &wtransport::error::ConnectionError) -> WtError {
    WtError::with_code(connection_error_code(err), err.to_string())
}

fn connection_error_code(err: &wtransport::error::ConnectionError) -> WtCode {
    use wtransport::error::ConnectionError as C;
    match err {
        C::TimedOut => WtCode::ESessionIdleTimeout,
        C::LocallyClosed | C::ApplicationClosed(_) => WtCode::ESessionClosed,
        C::ConnectionClosed(_) | C::LocalH3Error(_) | C::QuicProto(_) | C::CidsExhausted => {
            WtCode::EInternal
        }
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

/// A stream that could not be opened: `NotConnected` means the session
/// already ended; a refused stream is a transport-level refusal.
pub fn stream_opening_error(err: &wtransport::error::StreamOpeningError) -> WtError {
    use wtransport::error::StreamOpeningError as S;
    let code = match err {
        S::NotConnected => WtCode::ESessionClosed,
        S::Refused => WtCode::ELimitExceeded,
    };
    WtError::with_code(code, err.to_string())
}

/// Detail of the refusal of a stream open the peer has given no QUIC stream
/// credit for. JS reads it to wait for the peer rather than for a local slot.
pub const PEER_STREAM_CREDIT_DETAIL: &str = "no stream credit from the peer";

/// A stream open refused for lack of peer stream credit.
pub fn peer_stream_credit_error() -> WtError {
    WtError::with_code(
        WtCode::ELimitExceeded,
        PEER_STREAM_CREDIT_DETAIL.to_string(),
    )
}

#[cfg(test)]
#[path = "error_tests.rs"]
mod tests;
