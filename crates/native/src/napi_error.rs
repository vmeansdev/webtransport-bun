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
