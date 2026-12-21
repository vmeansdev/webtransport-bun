//! N-API buffer transfer and ToNapiValue for PayloadBuffer.
#![expect(
    unsafe_code,
    reason = "ToNapiValue is an unsafe trait method that hands the payload to the N-API helpers; each block is one documented call"
)]

use super::*;

impl ToNapiValue for PayloadBuffer {
    unsafe fn to_napi_value(env: sys::napi_env, val: Self) -> Result<sys::napi_value> {
        let len = val.as_ref().len();
        match plan_delivery(len, payload_delivery_mode()) {
            // SAFETY: napi calls `to_napi_value` with a live `env` on the JS thread.
            PayloadDeliveryPlan::Empty => unsafe { empty_payload_value(env) },
            // SAFETY: as above; `len` is not zero here, and the fill covers it all.
            PayloadDeliveryPlan::EngineOwnedArrayBuffer => unsafe {
                engine_owned_arraybuffer(env, len, |dst| {
                    dst.write_copy_of_slice(val.as_ref());
                })
            },
            PayloadDeliveryPlan::EngineOwnedBufferCopy => {
                // Escape-hatch path: an engine-allocated copy whose bytes land
                // in JSC aux memory. Collectable, but its allocation never
                // drives the collector — long floods rely on a full GC
                // something else causes.
                let mut ret = ptr::null_mut();
                napi::check_status!(
                    // SAFETY: as above; `val` holds `len` readable bytes.
                    unsafe {
                        sys::napi_create_buffer_copy(
                            env,
                            len,
                            val.as_ref().as_ptr().cast::<c_void>(),
                            ptr::null_mut(),
                            &mut ret,
                        )
                    },
                    "Failed to create payload buffer copy"
                )?;
                Ok(ret)
            }
            // The external handover's finalizer owns a `Vec`; a `Shared`
            // payload above the engine-owned bound falls back to one copy.
            // Unreachable in practice: datagrams sit under the MTU and the
            // in-scope stream chunks under 4 KiB, both far below the bound.
            // SAFETY: as above; `len` is not zero here.
            PayloadDeliveryPlan::ExternalAccounted => unsafe {
                external_payload_to_napi_value(env, val.into_vec())
            },
        }
    }
}

#[cfg(test)]
#[path = "napi_transfer_tests.rs"]
mod tests;
