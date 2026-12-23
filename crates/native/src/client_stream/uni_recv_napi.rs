//! The N-API class over [`UniRecvStream`]: method bodies settle promises and hand over payloads.

use super::bidi_napi::{STREAM_UNSETTLED, failure, read_outcome};
use super::sink_napi::{
    NativeStreamSinkOptions, SinkPin, StreamSinkOpenInfo, StreamSinkStatsSnapshot,
};
use super::*;
use crate::napi_error::{IntoNapi, NapiReturn};
use crate::promise_napi::SpawnSettled;
use napi::bindgen_prelude::Either;
use napi::{Env, JsObject, JsTypedArray, Result};
use napi_derive::napi;

#[napi]
pub struct ClientUniRecvHandle {
    stream: UniRecvStream,
    sink_pin: SinkPin,
}

impl From<UniRecvStream> for ClientUniRecvHandle {
    fn from(stream: UniRecvStream) -> Self {
        Self {
            stream,
            sink_pin: SinkPin::default(),
        }
    }
}

/// See `ClientBidiStreamHandle`'s methods.
#[napi]
impl ClientUniRecvHandle {
    #[napi(ts_return_type = "Promise<Uint8Array | Error | null>")]
    pub fn read(&self, env: Env) -> Result<JsObject> {
        let core = self.stream.core();
        env.spawn_settled(STREAM_UNSETTLED, async move {
            Ok(read_outcome(core.read_inner().await))
        })
    }

    #[napi(ts_return_type = "Promise<Uint8Array | Error | null>")]
    pub fn read_batch(&self, env: Env, max_bytes: u32) -> Result<JsObject> {
        let core = self.stream.core();
        env.spawn_settled(STREAM_UNSETTLED, async move {
            Ok(read_outcome(core.read_batch_inner(max_bytes).await))
        })
    }

    #[napi(ts_return_type = "Promise<Error | null>")]
    pub fn feed_read_group(
        &self,
        env: Env,
        group_id: u32,
        key: u32,
        max_bytes: u32,
    ) -> Result<JsObject> {
        let core = self.stream.core();
        env.spawn_settled(STREAM_UNSETTLED, async move {
            Ok(failure(
                core.feed_read_group_inner(group_id, key, max_bytes).await,
            ))
        })
    }

    #[napi]
    pub fn open_read_sink(
        &self,
        env: Env,
        sab: JsTypedArray,
        opts: NativeStreamSinkOptions,
    ) -> Either<StreamSinkOpenInfo, String> {
        self.sink_pin.open(env, sab, |lender| {
            self.stream.open_sink(&opts.into(), |options, producer| {
                lender.lend(options, producer)
            })
        })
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
        self.sink_pin
            .release(env, sink_memory_is_free(&self.stream.sink))
    }

    #[napi]
    pub fn sink_stats(&self) -> Option<StreamSinkStatsSnapshot> {
        sink_stats_of(&self.stream.sink).map(Into::into)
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
