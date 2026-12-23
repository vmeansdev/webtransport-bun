//! The one error type, with a case for each code.

use webtransport_core::error::{WtCode, WtError};

/// Why a call failed. `reason` is for logs: its wording may change.
#[derive(Debug, Clone, uniffi::Error)]
pub enum WebTransportError {
    InvalidArgument {
        reason: String,
    },
    UnsupportedArgument {
        reason: String,
    },
    Tls {
        reason: String,
    },
    HandshakeTimeout {
        reason: String,
    },
    SessionClosed {
        reason: String,
    },
    SessionIdleTimeout {
        reason: String,
    },
    /// The peer reset the stream, with this code if it is known.
    StreamReset {
        code: Option<u32>,
        reason: String,
    },
    /// The peer asked to stop sending, with this code if it is known.
    StopSending {
        code: Option<u32>,
        reason: String,
    },
    /// What was sent is too large, or a queue is full.
    QueueFull {
        reason: String,
    },
    BackpressureTimeout {
        reason: String,
    },
    LimitExceeded {
        reason: String,
    },
    RateLimited {
        reason: String,
    },
    Internal {
        reason: String,
    },
    /// A `try` call that would have to wait.
    WouldBlock,
    /// The stream already has an operation of this kind.
    Busy,
    Cancelled,
}

pub(crate) type Result<T> = std::result::Result<T, WebTransportError>;

impl WebTransportError {
    pub(crate) fn invalid(reason: impl Into<String>) -> Self {
        Self::InvalidArgument {
            reason: reason.into(),
        }
    }

    pub(crate) fn wire(code: impl Into<String>) -> Self {
        WtError::from_wire(code.into()).into()
    }
}

impl std::fmt::Display for WebTransportError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidArgument { reason }
            | Self::UnsupportedArgument { reason }
            | Self::Tls { reason }
            | Self::HandshakeTimeout { reason }
            | Self::SessionClosed { reason }
            | Self::SessionIdleTimeout { reason }
            | Self::StreamReset { reason, .. }
            | Self::StopSending { reason, .. }
            | Self::QueueFull { reason }
            | Self::BackpressureTimeout { reason }
            | Self::LimitExceeded { reason }
            | Self::RateLimited { reason }
            | Self::Internal { reason } => f.write_str(reason),
            Self::WouldBlock => f.write_str("it would have to wait"),
            Self::Busy => f.write_str("the stream is busy with another one"),
            Self::Cancelled => f.write_str("cancelled"),
        }
    }
}

impl std::error::Error for WebTransportError {}

impl From<WtError> for WebTransportError {
    fn from(error: WtError) -> Self {
        let visible = error.visible_code();
        let known = WtCode::ALL
            .into_iter()
            .find(|code| code.as_str() == visible);
        let code = error.stream_code();
        let reason = error.to_string();
        match known {
            Some(WtCode::EInvalidArgument) => Self::InvalidArgument { reason },
            Some(WtCode::EUnsupportedArgument) => Self::UnsupportedArgument { reason },
            Some(WtCode::ETls) => Self::Tls { reason },
            Some(WtCode::EHandshakeTimeout) => Self::HandshakeTimeout { reason },
            Some(WtCode::ESessionClosed) => Self::SessionClosed { reason },
            Some(WtCode::ESessionIdleTimeout) => Self::SessionIdleTimeout { reason },
            Some(WtCode::EStreamReset) => Self::StreamReset { code, reason },
            Some(WtCode::EStopSending) => Self::StopSending { code, reason },
            Some(WtCode::EQueueFull) => Self::QueueFull { reason },
            Some(WtCode::EBackpressureTimeout) => Self::BackpressureTimeout { reason },
            Some(WtCode::ELimitExceeded) => Self::LimitExceeded { reason },
            Some(WtCode::ERateLimited) => Self::RateLimited { reason },
            Some(WtCode::EInternal) | None => Self::Internal { reason },
        }
    }
}
