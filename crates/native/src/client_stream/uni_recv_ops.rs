//! ClientUniRecvHandle sink lifecycle and stop_sending operations.

use super::*;
use crate::error::{from_reason as wt_from_reason, WtResult};
use crate::stream_sink::{NativeStreamSinkOptions, StreamSinkOpenInfo};
use napi::{Env, JsTypedArray};
use std::sync::atomic::Ordering;

impl ClientUniRecvHandle {
    /// Open a native read sink on this stream (RFC_STREAM_SINK); see the
    /// bidi handle's twin for the contract.
    pub(super) fn open_read_sink_inner(
        &self,
        env: Env,
        sab: JsTypedArray,
        options: NativeStreamSinkOptions,
    ) -> napi::bindgen_prelude::Either<StreamSinkOpenInfo, String> {
        open_read_sink_common(
            env,
            sab,
            options,
            SinkOpenCtx {
                ownership: &self.read_ownership,
                deferred_recv: &self.deferred_recv,
                deferred_terminal: &self.deferred_terminal,
                direct_bytes_consumed: &self.direct_bytes_consumed,
                sink: &self.sink,
                runtime: self.bridge_runtime,
            },
        )
    }

    pub(super) fn sink_close_begin_inner(&self) -> bool {
        match sink_of(&self.sink) {
            Some(sink) => {
                sink.stop.fire();
                true
            }
            None => false,
        }
    }

    pub(super) async fn sink_wait_exit_inner(&self, timeout_ms: f64) -> bool {
        match sink_of(&self.sink) {
            Some(sink) => wait_sink_exit(sink, timeout_ms).await,
            None => true,
        }
    }

    pub(super) fn stop_sending_inner(&self, code: u32) -> WtResult<()> {
        // Before the abort: a direct read in flight stops its stream with it.
        self.read_stop_code.store(code, Ordering::Release);
        self.read_ownership.mark_consumed();
        fire_sink_stop(&self.sink);
        self.read_aborted.store(true, Ordering::Release);
        self.read_abort.notify_waiters();
        self.read_hold.release();
        if let Ok(mut guard) = self.stop_tx.lock() {
            if let Some(tx) = guard.take() {
                if tx.send(code).is_err() {
                    return Err(wt_from_reason("E_SESSION_CLOSED"));
                }
            }
        }
        if let Ok(mut deferred) = self.deferred_recv.lock() {
            if let Some((recv_stream, _guard)) = deferred.take() {
                recv_stream.stop(code);
            }
        }
        Ok(())
    }
}
