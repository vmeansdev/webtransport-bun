//! The N-API class over [`BidiStream`]: method bodies settle promises and hand over payloads.

use super::sink_napi::{
    NativeStreamSinkOptions, SinkPin, StreamSinkOpenInfo, StreamSinkStatsSnapshot,
};
use super::*;
use crate::error::WtResult;
use crate::napi_error::{Failure, IntoNapi, NapiReturn};
use crate::payload_buffer::Delivered;
use crate::promise_napi::SpawnSettled;
use napi::bindgen_prelude::Either;
use napi::{Env, JsObject, JsTypedArray, Result};
use napi_derive::napi;

/// What a stream promise rejects with when its task ends without settling it.
pub(super) const STREAM_UNSETTLED: &str = "E_INTERNAL: stream operation ended unsettled";

#[napi]
pub struct ClientBidiStreamHandle {
    stream: BidiStream,
    sink_pin: SinkPin,
}

impl From<BidiStream> for ClientBidiStreamHandle {
    fn from(stream: BidiStream) -> Self {
        Self {
            stream,
            sink_pin: SinkPin::default(),
        }
    }
}

/// The read, write and wait methods resolve as the `async fn` methods they
/// were did; each runs a future that owns the core and settles through
/// promise_napi, so a worker torn down with one in flight leaves both intact.
#[napi]
impl ClientBidiStreamHandle {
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

    #[napi(
        ts_args_type = "chunk: Buffer",
        ts_return_type = "Promise<Error | null>"
    )]
    pub fn write(&self, env: Env, chunk: WriteChunk) -> Result<JsObject> {
        let core = self.stream.core();
        let bytes = chunk.into_vec();
        env.spawn_settled(STREAM_UNSETTLED, async move {
            Ok(failure(core.write_bytes(bytes).await))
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

    /// Reset the send half (RESET_STREAM) and nothing else: the receive half
    /// keeps delivering until it ends or `stop_sending` stops it, as a W3C
    /// `writable.abort()` requires. Callers tearing down the whole stream
    /// call `stop_sending` as well, or `dispose`.
    #[napi]
    pub fn reset(&self, code: u32) -> NapiReturn<()> {
        self.stream.reset(code).into_napi()
    }

    #[napi]
    pub fn stop_sending(&self, code: u32) -> NapiReturn<()> {
        self.stream.stop_sending(code).into_napi()
    }

    #[napi]
    pub fn finish(&self) -> NapiReturn<()> {
        self.stream.finish().into_napi()
    }

    #[napi(ts_return_type = "Promise<Error | null>")]
    pub fn finish_wait(&self, env: Env) -> Result<JsObject> {
        let core = self.stream.core();
        env.spawn_settled(STREAM_UNSETTLED, async move {
            Ok(failure(core.finish_wait_inner().await))
        })
    }

    #[napi]
    pub fn dispose(&self) -> NapiReturn<()> {
        self.stream.dispose();
        Ok(())
    }
}

/// A read's resolve value: the payload, null at the end, or the error.
/// Reads never reject.
pub(super) fn read_outcome<T: Delivered>(
    result: WtResult<Option<T>>,
) -> Option<Either<T::Payload, Failure>> {
    match result {
        Ok(Some(value)) => Some(Either::A(value.into())),
        Ok(None) => None,
        Err(error) => Some(Either::B(Failure(error))),
    }
}

/// A write's or finish's resolve value: null on success, else the error.
pub(super) fn failure(result: WtResult<()>) -> Option<Failure> {
    result.err().map(Failure)
}
