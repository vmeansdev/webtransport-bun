//! What a caller decides by: the code it sees and what the peer did.

use super::{WtCode, WtError};

/// The code a mapped message is reported under: the leading code, unless that is a wrapper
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

/// A failure the peer caused, as fields a caller can act on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PeerCause {
    /// It reset its sending half with this application code.
    Reset(u32),
    /// It asked this side to stop sending, with this application code.
    Stopped(u32),
    /// It has granted no credit for another stream, so waiting for a local
    /// slot would not help.
    NoStreamCredit,
}

impl WtError {
    pub fn caused_by(mut self, peer: PeerCause) -> Self {
        self.peer = Some(peer);
        self
    }

    /// The code a caller decides by; see [`caller_visible_code`]. A stream
    /// sink's own `E_SINK_*` codes are reported as they are.
    pub fn visible_code(&self) -> &str {
        if self.exact && self.detail.starts_with("E_SINK_") {
            return self.detail.split(':').next().unwrap_or(&self.detail);
        }
        caller_visible_code(&self.to_string())
    }

    /// The application code of the peer's RESET_STREAM or STOP_SENDING.
    pub fn stream_code(&self) -> Option<u32> {
        match self.peer? {
            PeerCause::Reset(code) | PeerCause::Stopped(code) => Some(code),
            PeerCause::NoStreamCredit => None,
        }
    }
}
