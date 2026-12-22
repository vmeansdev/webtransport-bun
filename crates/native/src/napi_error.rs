//! Where the engine's errors become N-API ones. Nothing else converts them.

use crate::error::{WtError, WtResult};

/// The same outcome as N-API reports it. The message crosses unchanged,
/// because JS classifies errors by its leading `E_*` code.
pub(crate) trait IntoNapi {
    type Napi;

    fn into_napi(self) -> Self::Napi;
}

impl IntoNapi for WtError {
    type Napi = napi::Error;

    fn into_napi(self) -> napi::Error {
        // Sync entrypoints need `Error` (Status), not `Error<String>`.
        napi::Error::from_reason(self.to_string())
    }
}

impl<T> IntoNapi for WtResult<T> {
    type Napi = napi::Result<T>;

    fn into_napi(self) -> napi::Result<T> {
        self.map_err(WtError::into_napi)
    }
}

/// What a synchronous `#[napi]` method returns when JS should receive its
/// failure as an `Error` value. The macro throws only for the literal name
/// `Result`; behind an alias the error is returned instead.
pub(crate) type NapiReturn<T> = napi::Result<T>;

/// [`crate::panic_guard::catch_panic`] for a body that fails with N-API errors.
pub(crate) fn catch_panic<R>(
    body: impl FnOnce() -> napi::Result<R> + std::panic::UnwindSafe,
) -> napi::Result<R> {
    crate::panic_guard::catch_panic(|| Ok(body())).into_napi()?
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::{WtCode, from_static_code};

    /// Every code as JavaScript receives it, with and without a detail.
    #[test]
    fn each_code_crosses_to_napi_as_its_wire_string() {
        let wire = [
            (WtCode::EInvalidArgument, "E_INVALID_ARGUMENT"),
            (WtCode::EUnsupportedArgument, "E_UNSUPPORTED_ARGUMENT"),
            (WtCode::ETls, "E_TLS"),
            (WtCode::EHandshakeTimeout, "E_HANDSHAKE_TIMEOUT"),
            (WtCode::ESessionClosed, "E_SESSION_CLOSED"),
            (WtCode::ESessionIdleTimeout, "E_SESSION_IDLE_TIMEOUT"),
            (WtCode::EStreamReset, "E_STREAM_RESET"),
            (WtCode::EStopSending, "E_STOP_SENDING"),
            (WtCode::EQueueFull, "E_QUEUE_FULL"),
            (WtCode::EBackpressureTimeout, "E_BACKPRESSURE_TIMEOUT"),
            (WtCode::ELimitExceeded, "E_LIMIT_EXCEEDED"),
            (WtCode::ERateLimited, "E_RATE_LIMITED"),
            (WtCode::EInternal, "E_INTERNAL"),
        ];
        assert_eq!(wire.map(|(code, _)| code), WtCode::ALL);
        for (code, text) in wire {
            let bare = WtError::bare(code).into_napi();
            assert_eq!(bare.status, napi::Status::GenericFailure);
            assert_eq!(bare.reason, text);
            let detailed = WtError::new(code, "why".to_string()).into_napi();
            assert_eq!(detailed.reason, format!("{text}: why"));
            assert_eq!(from_static_code(text).into_napi().reason, text);
        }
    }
}
