//! Where the engine's errors become N-API ones. Nothing else converts them.

use crate::error::{PeerCause, WtError, WtResult};
use napi::bindgen_prelude::ToNapiValue;
use napi::sys::{napi_env, napi_value};
use napi::{Env, JsUnknown, NapiRaw, NapiValue};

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

/// A failure as JavaScript receives it: an `Error` with the wire message and,
/// as properties, what callers decide by: `code`, `streamErrorCode` (the peer's
/// reset or stop code) and `noPeerCredit` (it has room for no more streams).
pub(crate) struct Failure(pub(crate) WtError);

impl ToNapiValue for Failure {
    #[expect(unsafe_code, reason = "the trait hands over a raw environment")]
    unsafe fn to_napi_value(env: napi_env, failure: Self) -> napi::Result<napi_value> {
        let Self(error) = failure;
        // SAFETY: the caller's environment, live for this call.
        let env = unsafe { Env::from_raw(env) };
        let mut object = env.create_error(napi::Error::from_reason(error.to_string()))?;
        object.set("code", error.visible_code())?;
        if let Some(code) = error.stream_code() {
            object.set("streamErrorCode", code)?;
        }
        if error.peer == Some(PeerCause::NoStreamCredit) {
            object.set("noPeerCredit", true)?;
        }
        // SAFETY: `object` belongs to the caller's scope.
        Ok(unsafe { object.raw() })
    }
}

/// `error` as a [`Failure`] value, on the JS thread `env` belongs to.
#[expect(unsafe_code, reason = "making a JS value from a raw one, in one scope")]
pub(crate) fn failure_value(env: Env, error: WtError) -> napi::Result<JsUnknown> {
    // SAFETY: `env` is live.
    let value = unsafe { Failure::to_napi_value(env.raw(), Failure(error)) }?;
    // SAFETY: the value was just made in this call's scope.
    unsafe { JsUnknown::from_raw(env.raw(), value) }
}

/// Throws `error` as a [`Failure`]. A `#[napi]` function returns what this
/// gives, which lets the exception through.
pub(crate) fn throw(env: Env, error: WtError) -> napi::Error {
    match failure_value(env, error).and_then(|value| env.throw(value)) {
        Ok(()) => napi::Error::new(napi::Status::PendingException, String::new()),
        Err(err) => err,
    }
}

/// Throws a refusal as a [`Failure`]; see [`throw`].
pub(crate) trait OrThrow<T> {
    fn or_throw(self, env: Env) -> napi::Result<T>;
}

impl<T> OrThrow<T> for WtResult<T> {
    fn or_throw(self, env: Env) -> napi::Result<T> {
        self.map_err(|error| throw(env, error))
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
