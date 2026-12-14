//! External memory accounting guard for PayloadBuffer.

use super::*;

/// Where an external-memory adjustment goes. Production reports to the engine;
/// tests record, so the guard's state machine is exercised as shipped rather
/// than re-described.
pub(crate) trait ExternalMemoryAdjuster {
    fn adjust(&self, delta: i64);
}

pub(super) struct EnvAdjuster(sys::napi_env);

impl ExternalMemoryAdjuster for EnvAdjuster {
    fn adjust(&self, delta: i64) {
        unsafe { adjust_external_memory(self.0, delta) };
    }
}

/// Balances the one explicit charge the external handover makes.
///
/// Constructed armed and already charged. `disarm` is called only once the
/// finalizer owns the bytes and will issue the matching decrement itself;
/// every other exit — a construction failure, the copied-buffer fallback, an
/// early `?`, a panic unwind — drops the guard, which refunds. The charge and
/// the refund therefore cannot drift apart by construction.
pub(crate) struct ExternalAccountingGuard<'a, A: ExternalMemoryAdjuster> {
    pub(super) adjuster: &'a A,
    pub(super) bytes: i64,
    pub(super) armed: bool,
}

impl<'a, A: ExternalMemoryAdjuster> ExternalAccountingGuard<'a, A> {
    pub(crate) fn charge(adjuster: &'a A, len: usize) -> Self {
        adjuster.adjust(len as i64);
        Self {
            adjuster,
            bytes: len as i64,
            armed: true,
        }
    }

    /// Hand the outstanding decrement to the finalizer.
    pub(crate) fn disarm(mut self) {
        self.armed = false;
    }
}

impl<A: ExternalMemoryAdjuster> Drop for ExternalAccountingGuard<'_, A> {
    fn drop(&mut self) {
        if self.armed {
            self.adjuster.adjust(-self.bytes);
        }
    }
}

/// Allocate an engine-owned arraybuffer of `len` bytes, let `fill` write the
/// payload into it once, and wrap it in a `Uint8Array`.
///
/// The fill callback is what lets a payload assembled from several transport
/// segments pay exactly one copy: the segments are written straight into the
/// engine's allocation instead of being concatenated into an intermediate
/// `Vec` first.
pub(crate) unsafe fn engine_owned_arraybuffer(
    env: sys::napi_env,
    len: usize,
    fill: impl FnOnce(&mut [u8]),
) -> Result<sys::napi_value> {
    let mut data = ptr::null_mut();
    let mut ab = ptr::null_mut();
    napi::check_status!(
        unsafe { sys::napi_create_arraybuffer(env, len, &mut data, &mut ab) },
        "Failed to create payload arraybuffer"
    )?;
    fill(unsafe { std::slice::from_raw_parts_mut(data.cast::<u8>(), len) });
    let mut ret = ptr::null_mut();
    napi::check_status!(
        unsafe {
            sys::napi_create_typedarray(env, sys::TypedarrayType::uint8_array, len, ab, 0, &mut ret)
        },
        "Failed to create payload typedarray"
    )?;
    Ok(ret)
}

/// The `buffer-copy` escape hatch for a segmented payload: an engine-allocated
/// `Buffer` the caller fills in place. `napi_create_buffer_copy` cannot express
/// this without an intermediate concatenation, and the two differ only in who
/// writes the bytes — the buffer is engine-owned and engine-accounted either
/// way.
pub(crate) unsafe fn engine_owned_buffer(
    env: sys::napi_env,
    len: usize,
    fill: impl FnOnce(&mut [u8]),
) -> Result<sys::napi_value> {
    let mut data = ptr::null_mut();
    let mut ret = ptr::null_mut();
    napi::check_status!(
        unsafe { sys::napi_create_buffer(env, len, &mut data, &mut ret) },
        "Failed to create payload buffer"
    )?;
    fill(unsafe { std::slice::from_raw_parts_mut(data.cast::<u8>(), len) });
    Ok(ret)
}

/// The empty payload: Rust hands out a dangling pointer for empty allocations,
/// which the external path rejects, and an empty engine buffer needs no
/// accounting.
pub(crate) unsafe fn empty_payload_value(env: sys::napi_env) -> Result<sys::napi_value> {
    let mut ret = ptr::null_mut();
    napi::check_status!(
        unsafe { sys::napi_create_buffer(env, 0, ptr::null_mut(), &mut ret) },
        "Failed to create empty payload buffer"
    )?;
    Ok(ret)
}

unsafe extern "C" fn finalize_payload(env: sys::napi_env, _data: *mut c_void, hint: *mut c_void) {
    with_finalize_hint(hint, |owned| {
        let bytes = unsafe { Box::from_raw(owned.cast::<Vec<u8>>()) };
        unsafe { adjust_external_memory(env, -(bytes.len() as i64)) };
        drop(bytes);
    });
}

pub(super) fn with_finalize_hint(hint: *mut c_void, release: impl FnOnce(*mut c_void)) {
    if hint.is_null() {
        return;
    }
    release(hint);
}

// Classify ownership before any raw allocation can be reclaimed.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum ExternalDisposition {
    Copy,
    Reject,
    Transfer,
}

pub(super) fn external_disposition(status: sys::napi_status) -> ExternalDisposition {
    if status == sys::Status::napi_no_external_buffers_allowed {
        ExternalDisposition::Copy
    } else if status != sys::Status::napi_ok {
        ExternalDisposition::Reject
    } else {
        ExternalDisposition::Transfer
    }
}

/// Hand our own allocation to the engine, with the one explicit charge held by
/// an armed guard until the finalizer takes over the matching decrement.
pub(crate) unsafe fn external_payload_to_napi_value(
    env: sys::napi_env,
    bytes: Vec<u8>,
    len: usize,
) -> Result<sys::napi_value> {
    let adjuster = EnvAdjuster(env);
    let accounting = ExternalAccountingGuard::charge(&adjuster, len);

    let mut ret = ptr::null_mut();
    let mut boxed = Box::new(bytes);
    let data = boxed.as_mut_ptr();
    let hint = Box::into_raw(boxed);
    let status = unsafe {
        sys::napi_create_external_buffer(
            env,
            len,
            data.cast::<c_void>(),
            Some(finalize_payload),
            hint.cast::<c_void>(),
            &mut ret,
        )
    };

    match external_disposition(status) {
        ExternalDisposition::Copy => {
            // Engine copied-buffer fallback: it owns and accounts the copy, so
            // release ours and let the guard undo our adjustment.
            let bytes = unsafe { Box::from_raw(hint) };
            let copy_status = unsafe {
                sys::napi_create_buffer_copy(
                    env,
                    len,
                    bytes.as_ptr().cast::<c_void>(),
                    ptr::null_mut(),
                    &mut ret,
                )
            };
            drop(bytes);
            napi::check_status!(copy_status, "Failed to copy payload buffer")?;
        }
        ExternalDisposition::Reject => {
            drop(unsafe { Box::from_raw(hint) });
            napi::check_status!(status, "Failed to create payload buffer")?;
        }
        // The finalizer now owns the bytes and their decrement.
        ExternalDisposition::Transfer => accounting.disarm(),
    }
    Ok(ret)
}
