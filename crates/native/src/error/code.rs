//! The stable `E_*` codes and their wire spelling.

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
    pub(super) fn as_str(self) -> &'static str {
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

    pub(super) fn parse(message: &str) -> Option<Self> {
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

    /// Every code, in declaration order. A new variant must be added here and
    /// to `ordinal`, which does not compile without it; the ordinal test then
    /// checks that this list holds each variant once, at its own position.
    pub(super) const ALL: [WtCode; 13] = [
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

    /// Codes whose detail carries the `codeless: ` marker: an error nobody
    /// classified.
    pub(super) fn is_codeless(self) -> bool {
        match self {
            Self::EInternal => true,
            Self::EInvalidArgument
            | Self::EUnsupportedArgument
            | Self::ETls
            | Self::EHandshakeTimeout
            | Self::ESessionClosed
            | Self::ESessionIdleTimeout
            | Self::EStreamReset
            | Self::EStopSending
            | Self::EQueueFull
            | Self::EBackpressureTimeout
            | Self::ELimitExceeded
            | Self::ERateLimited => false,
        }
    }

    /// Codes that wrap a more specific cause later in the message.
    pub(super) fn is_wrapper(self) -> bool {
        match self {
            Self::ESessionClosed | Self::EInternal => true,
            Self::EInvalidArgument
            | Self::EUnsupportedArgument
            | Self::ETls
            | Self::EHandshakeTimeout
            | Self::ESessionIdleTimeout
            | Self::EStreamReset
            | Self::EStopSending
            | Self::EQueueFull
            | Self::EBackpressureTimeout
            | Self::ELimitExceeded
            | Self::ERateLimited => false,
        }
    }
}

/// How many variants `WtCode` has; raise it with the new variant's ordinal.
#[cfg(test)]
pub(super) const VARIANTS: usize = 13;

/// Position of each variant in [`WtCode::ALL`]. Exhaustive, so a new variant
/// fails to compile here until it is numbered.
#[cfg(test)]
pub(super) const fn ordinal(code: WtCode) -> usize {
    match code {
        WtCode::EInvalidArgument => 0,
        WtCode::EUnsupportedArgument => 1,
        WtCode::ETls => 2,
        WtCode::EHandshakeTimeout => 3,
        WtCode::ESessionClosed => 4,
        WtCode::ESessionIdleTimeout => 5,
        WtCode::EStreamReset => 6,
        WtCode::EStopSending => 7,
        WtCode::EQueueFull => 8,
        WtCode::EBackpressureTimeout => 9,
        WtCode::ELimitExceeded => 10,
        WtCode::ERateLimited => 11,
        WtCode::EInternal => 12,
    }
}
