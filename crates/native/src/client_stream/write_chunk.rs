//! The chunk a stream write copies on its JS thread.

use napi::Result;

/// A chunk JavaScript writes, copied while the call is still on its JS thread.
///
/// A napi-rs `Buffer` argument holds a reference to the JS value and releases
/// it wherever the write's future drops it, a runtime thread. napi-rs 2 sends
/// such a release to the threadsafe function of the first environment that
/// loaded the addon, so a worker's chunk had its reference deleted on the main
/// thread's isolate and crashed the process. Copied on conversion, as the
/// write copied it anyway, the chunk holds no reference to release.
pub struct WriteChunk(Vec<u8>);

impl WriteChunk {
    pub(crate) fn into_vec(self) -> Vec<u8> {
        self.0
    }
}

impl napi::bindgen_prelude::TypeName for WriteChunk {
    fn type_name() -> &'static str {
        "Buffer"
    }

    fn value_type() -> napi::ValueType {
        napi::ValueType::Object
    }
}

#[expect(unsafe_code, reason = "FromNapiValue is an unsafe trait method")]
impl napi::bindgen_prelude::FromNapiValue for WriteChunk {
    unsafe fn from_napi_value(
        env: napi::sys::napi_env,
        value: napi::sys::napi_value,
    ) -> Result<Self> {
        // SAFETY: napi calls this on the JS thread with a live `env` and this
        // call's argument; the slice is copied before it returns.
        let bytes = unsafe { napi::bindgen_prelude::BufferSlice::from_napi_value(env, value) }?;
        Ok(Self(bytes.to_vec()))
    }
}
