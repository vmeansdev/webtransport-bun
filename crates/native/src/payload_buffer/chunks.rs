//! One batched stream read handed to JavaScript.

use super::*;
use crate::client_stream::CoalescedChunks;

/// A read's chunks delivered as a single `Uint8Array`: copied once, into the
/// engine's allocation, with their reservations released only after that.
pub struct ChunksPayload(CoalescedChunks);

impl Delivered for CoalescedChunks {
    type Payload = ChunksPayload;
}

impl From<CoalescedChunks> for ChunksPayload {
    fn from(chunks: CoalescedChunks) -> Self {
        Self(chunks)
    }
}

impl TypeName for ChunksPayload {
    fn type_name() -> &'static str {
        "Uint8Array"
    }

    fn value_type() -> ValueType {
        ValueType::Object
    }
}

#[expect(unsafe_code, reason = "ToNapiValue is an unsafe trait method")]
impl ToNapiValue for ChunksPayload {
    unsafe fn to_napi_value(env: sys::napi_env, val: Self) -> Result<sys::napi_value> {
        let val = val.0;
        let len = val.total_bytes();
        match plan_delivery(len, payload_delivery_mode()) {
            // SAFETY: napi calls `to_napi_value` with a live `env` on the JS thread.
            PayloadDeliveryPlan::Empty => unsafe { empty_payload_value(env) },
            // SAFETY: as above; `len` is not zero here, and `copy_to` fills it all.
            PayloadDeliveryPlan::EngineOwnedArrayBuffer => unsafe {
                engine_owned_arraybuffer(env, len, |dst| val.copy_to(dst))
            },
            // SAFETY: as above; `len` is not zero here, and `copy_to` fills it all.
            PayloadDeliveryPlan::EngineOwnedBufferCopy => unsafe {
                engine_owned_buffer(env, len, |dst| val.copy_to(dst))
            },
            // SAFETY: as above; `len` is not zero here.
            PayloadDeliveryPlan::ExternalAccounted => unsafe {
                external_payload_to_napi_value(env, val.to_contiguous())
            },
        }
    }
}
