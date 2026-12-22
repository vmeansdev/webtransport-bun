//! The N-API class over [`UniRecvStream`]: method bodies settle promises and hand over payloads.

use super::bidi_napi::{STREAM_UNSETTLED, read_outcome};
use super::*;
use crate::napi_error::{IntoNapi, NapiReturn};
use crate::promise_napi::SpawnSettled;
use crate::stream_sink::{NativeStreamSinkOptions, StreamSinkOpenInfo, StreamSinkStatsSnapshot};
use napi::bindgen_prelude::Either;
use napi::{Env, JsObject, JsTypedArray, Result};
use napi_derive::napi;

#[napi]
pub struct ClientUniRecvHandle {
    stream: UniRecvStream,
}

impl From<UniRecvStream> for ClientUniRecvHandle {
    fn from(stream: UniRecvStream) -> Self {
        Self { stream }
    }
}

/// See `ClientBidiStreamHandle`'s methods.
#[napi]
impl ClientUniRecvHandle {
    #[napi(ts_return_type = "Promise<Uint8Array | string | null>")]
    pub fn read(&self, env: Env) -> Result<JsObject> {
        let core = self.stream.core();
        env.spawn_settled(STREAM_UNSETTLED, async move {
            Ok(read_outcome(core.read_inner().await))
        })
    }

    #[napi(ts_return_type = "Promise<Uint8Array | string | null>")]
    pub fn read_batch(&self, env: Env, max_bytes: u32) -> Result<JsObject> {
        let core = self.stream.core();
        env.spawn_settled(STREAM_UNSETTLED, async move {
            Ok(read_outcome(core.read_batch_inner(max_bytes).await))
        })
    }

    #[napi(ts_return_type = "Promise<string | null>")]
    pub fn feed_read_group(
        &self,
        env: Env,
        group_id: u32,
        key: u32,
        max_bytes: u32,
    ) -> Result<JsObject> {
        let core = self.stream.core();
        env.spawn_settled(STREAM_UNSETTLED, async move {
            Ok(core.feed_read_group_inner(group_id, key, max_bytes).await)
        })
    }

    #[napi]
    pub fn open_read_sink(
        &self,
        env: Env,
        sab: JsTypedArray,
        opts: NativeStreamSinkOptions,
    ) -> Either<StreamSinkOpenInfo, String> {
        self.stream.open_read_sink_inner(env, sab, opts)
    }

    #[napi]
    pub fn sink_close_begin(&self) -> bool {
        self.stream.sink_close_begin_inner()
    }

    #[napi(ts_return_type = "Promise<boolean>")]
    pub fn sink_wait_exit(&self, env: Env, timeout_ms: f64) -> Result<JsObject> {
        let core = self.stream.core();
        env.spawn_settled(STREAM_UNSETTLED, async move {
            Ok(core.sink_wait_exit_inner(timeout_ms).await)
        })
    }

    #[napi]
    pub fn sink_release_buffer(&self, env: Env) -> bool {
        super::sink_release_buffer_common(env, &self.stream.sink)
    }

    #[napi]
    pub fn sink_stats(&self) -> Option<StreamSinkStatsSnapshot> {
        super::sink_stats_common(&self.stream.sink)
    }

    #[napi]
    pub fn stop_sending(&self, code: u32) -> NapiReturn<()> {
        self.stream.stop_sending(code).into_napi()
    }

    #[napi]
    pub fn dispose(&self) -> NapiReturn<()> {
        self.stream.dispose();
        Ok(())
    }
}
