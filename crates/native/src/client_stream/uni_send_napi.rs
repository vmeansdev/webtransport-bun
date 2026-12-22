//! The N-API class over [`UniSendStream`]: method bodies settle promises and hand over payloads.

use super::bidi_napi::{STREAM_UNSETTLED, error_reason};
use super::*;
use crate::napi_error::NapiReturn;
use crate::promise_napi::SpawnSettled;
use napi::{Env, JsObject, Result};
use napi_derive::napi;

#[napi]
pub struct ClientUniSendHandle {
    stream: UniSendStream,
}

impl From<UniSendStream> for ClientUniSendHandle {
    fn from(stream: UniSendStream) -> Self {
        Self { stream }
    }
}

/// See `ClientBidiStreamHandle`'s methods.
#[napi]
impl ClientUniSendHandle {
    /// Never rejects (see read): resolves null on success, the error code
    /// string on failure.
    #[napi(
        ts_args_type = "chunk: Buffer",
        ts_return_type = "Promise<string | null>"
    )]
    pub fn write(&self, env: Env, chunk: WriteChunk) -> Result<JsObject> {
        let core = self.stream.core();
        let bytes = chunk.into_vec();
        env.spawn_settled(STREAM_UNSETTLED, async move {
            Ok(error_reason(core.write_bytes(bytes).await))
        })
    }

    #[napi]
    pub fn reset(&self, code: u32) -> NapiReturn<()> {
        self.stream.reset(code);
        Ok(())
    }

    #[napi]
    pub fn finish(&self) -> NapiReturn<()> {
        self.stream.finish();
        Ok(())
    }

    /// Never rejects (see read): resolves null on success, the error code
    /// string on failure.
    #[napi(ts_return_type = "Promise<string | null>")]
    pub fn finish_wait(&self, env: Env) -> Result<JsObject> {
        let core = self.stream.core();
        env.spawn_settled(STREAM_UNSETTLED, async move {
            Ok(error_reason(core.finish_wait_inner().await))
        })
    }

    /// Release transport channels and bridge ownership immediately. N-API
    /// finalization may be delayed by the JS runtime, so stream wrappers call
    /// this during deterministic teardown instead of relying on GC.
    #[napi]
    pub fn dispose(&self) -> NapiReturn<()> {
        self.stream.dispose();
        Ok(())
    }
}
