//! Status numbers and `wt_error`.

use crate::buffer::wt_buf;
use crate::raw::Out;
use std::mem::MaybeUninit;
use webtransport_core::error::{WtCode, WtError};
use webtransport_core::panic_guard::catch_panic;

/// 0, or the number of one error. A number is never given to another error.
pub type wt_status = i32;

pub const WT_OK: wt_status = 0;
pub const WT_E_INVALID_ARGUMENT: wt_status = 1;
pub const WT_E_UNSUPPORTED_ARGUMENT: wt_status = 2;
pub const WT_E_TLS: wt_status = 3;
pub const WT_E_HANDSHAKE_TIMEOUT: wt_status = 4;
pub const WT_E_SESSION_CLOSED: wt_status = 5;
pub const WT_E_SESSION_IDLE_TIMEOUT: wt_status = 6;
pub const WT_E_STREAM_RESET: wt_status = 7;
pub const WT_E_STOP_SENDING: wt_status = 8;
pub const WT_E_QUEUE_FULL: wt_status = 9;
pub const WT_E_BACKPRESSURE_TIMEOUT: wt_status = 10;
pub const WT_E_LIMIT_EXCEEDED: wt_status = 11;
pub const WT_E_RATE_LIMITED: wt_status = 12;
pub const WT_E_INTERNAL: wt_status = 13;
/// A `try_` call that would have to wait.
pub const WT_E_WOULD_BLOCK: wt_status = 64;
/// The stream already has an operation of this kind pending.
pub const WT_E_BUSY: wt_status = 65;
/// The operation was cancelled, or its queue closed.
pub const WT_E_CANCELLED: wt_status = 66;
/// The handle was released, or is of another kind.
pub const WT_E_INVALID_HANDLE: wt_status = 67;
/// The completion queue is closed.
pub const WT_E_QUEUE_CLOSED: wt_status = 68;
/// An error code of an experimental feature; `detail` starts with its name.
pub const WT_E_EXPERIMENTAL: wt_status = 69;

/// `stream_code` is set: the code of the peer's RESET_STREAM or STOP_SENDING.
pub const WT_ERROR_HAS_STREAM_CODE: u32 = 1;
/// `session_code` is set: the code the session closed with.
pub const WT_ERROR_HAS_SESSION_CODE: u32 = 2;

/// Why a call or an operation failed. Its size never changes. A call fills in
/// the one it was passed also when it worked, with `WT_OK`.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct wt_error {
    pub code: wt_status,
    /// Which of the codes below are set, as `WT_ERROR_HAS_` bits.
    pub flags: u32,
    pub stream_code: u32,
    pub session_code: u32,
    pub reserved: [u32; 4],
    /// UTF-8 with a closing zero, cut short if need be. For logs: its wording
    /// may change in any version.
    pub detail: [u8; 256],
}

impl wt_error {
    pub(crate) const NONE: Self = Self {
        code: WT_OK,
        flags: 0,
        stream_code: 0,
        session_code: 0,
        reserved: [0; 4],
        detail: [0; 256],
    };
}

/// A failure on its way to C.
#[derive(Debug, Clone)]
pub(crate) struct Fault {
    pub(crate) status: wt_status,
    pub(crate) detail: String,
    pub(crate) stream_code: Option<u32>,
}

impl Fault {
    pub(crate) fn new(status: wt_status, detail: impl Into<String>) -> Self {
        Self {
            status,
            detail: detail.into(),
            stream_code: None,
        }
    }

    pub(crate) fn bare(status: wt_status) -> Self {
        Self::new(status, "")
    }

    pub(crate) fn invalid(detail: impl Into<String>) -> Self {
        Self::new(WT_E_INVALID_ARGUMENT, detail)
    }

    pub(crate) fn to_c(&self) -> wt_error {
        let mut error = wt_error {
            code: self.status,
            detail: crate::raw::fixed(&self.detail),
            ..wt_error::NONE
        };
        if let Some(code) = self.stream_code {
            error.flags |= WT_ERROR_HAS_STREAM_CODE;
            error.stream_code = code;
        }
        error
    }

    /// Fills in the caller's `wt_error`, if it passed one.
    pub(crate) fn describe(self, error: Out<'_, wt_error>) -> Self {
        if let Some(error) = error {
            error.write(self.to_c());
        }
        self
    }
}

pub(crate) fn status_of(code: WtCode) -> wt_status {
    match code {
        WtCode::EInvalidArgument => WT_E_INVALID_ARGUMENT,
        WtCode::EUnsupportedArgument => WT_E_UNSUPPORTED_ARGUMENT,
        WtCode::ETls => WT_E_TLS,
        WtCode::EHandshakeTimeout => WT_E_HANDSHAKE_TIMEOUT,
        WtCode::ESessionClosed => WT_E_SESSION_CLOSED,
        WtCode::ESessionIdleTimeout => WT_E_SESSION_IDLE_TIMEOUT,
        WtCode::EStreamReset => WT_E_STREAM_RESET,
        WtCode::EStopSending => WT_E_STOP_SENDING,
        WtCode::EQueueFull => WT_E_QUEUE_FULL,
        WtCode::EBackpressureTimeout => WT_E_BACKPRESSURE_TIMEOUT,
        WtCode::ELimitExceeded => WT_E_LIMIT_EXCEEDED,
        WtCode::ERateLimited => WT_E_RATE_LIMITED,
        WtCode::EInternal => WT_E_INTERNAL,
    }
}

impl From<WtError> for Fault {
    fn from(error: WtError) -> Self {
        let visible = error.visible_code();
        let status = WtCode::ALL
            .into_iter()
            .find(|code| code.as_str() == visible)
            .map_or(WT_E_EXPERIMENTAL, status_of);
        Self {
            status,
            stream_code: error.stream_code(),
            detail: error.to_string(),
        }
    }
}

pub(crate) fn guard(body: impl FnOnce() -> Result<(), Fault>) -> wt_status {
    match contained(body) {
        Ok(Ok(())) => WT_OK,
        Ok(Err(fault)) | Err(fault) => fault.status,
    }
}

/// For a function that returns a plain value: 0, false or null if it panics.
pub(crate) fn guard_value<T: NoValue>(body: impl FnOnce() -> T) -> T {
    contained(body).unwrap_or(T::NO_VALUE)
}

/// What a function returns when it has nothing to return.
pub(crate) trait NoValue {
    const NO_VALUE: Self;
}
macro_rules! zero {
    ($($type:ty)*) => { $(impl NoValue for $type { const NO_VALUE: Self = 0; })* };
}
zero!(u32 u64 usize);
impl NoValue for i32 {
    /// Only `wt_cq_wait` counts in this type, and it gives failures as
    /// negative statuses.
    const NO_VALUE: Self = -WT_E_INTERNAL;
}
impl NoValue for bool {
    const NO_VALUE: Self = false;
}
impl NoValue for () {
    const NO_VALUE: Self = ();
}
impl<T> NoValue for Option<Box<T>> {
    const NO_VALUE: Self = None;
}
impl<T> NoValue for *const T {
    const NO_VALUE: Self = std::ptr::null();
}

/// Runs what calls into the library with its panics turned into a fault.
pub(crate) fn contained<T>(body: impl FnOnce() -> T) -> Result<T, Fault> {
    catch_panic(std::panic::AssertUnwindSafe(|| Ok(body()))).map_err(Fault::from)
}

/// Runs a call and fills in `error` either way: its code is the outcome.
fn told<T>(error: Out<'_, wt_error>, body: impl FnOnce() -> Result<T, Fault>) -> Result<T, Fault> {
    match contained(body).and_then(|done| done) {
        Ok(value) => {
            init(error, wt_error::NONE);
            Ok(value)
        }
        Err(fault) => Err(fault.describe(error)),
    }
}

/// Runs a call that can explain its refusal.
pub(crate) fn explained(
    error: Out<'_, wt_error>,
    body: impl FnOnce() -> Result<(), Fault>,
) -> Result<(), Fault> {
    told(error, body)
}

/// Runs a call that gives a buffer or null. `error` tells a failure from
/// having nothing to give.
pub(crate) fn gives(
    error: Out<'_, wt_error>,
    body: impl FnOnce() -> Result<Option<Box<wt_buf>>, Fault>,
) -> Option<Box<wt_buf>> {
    told(error, body).unwrap_or(None)
}

/// Writes a struct's defaults, for the `_init` functions.
pub(crate) fn init<T>(out: Out<'_, T>, defaults: T) {
    if let Some(out) = out {
        MaybeUninit::write(out, defaults);
    }
}
