//! Unidirectional receive stream N-API handle struct, Drop, and thin N-API surface.

use super::bidi_handle::{STREAM_UNSETTLED, read_outcome};
use super::*;
use crate::napi_error::{IntoNapi, NapiReturn};
use crate::promise_napi::SpawnSettled;
use crate::read_ownership::ReadOwnership;
use crate::stream_sink::{NativeStreamSinkOptions, StreamSinkOpenInfo, StreamSinkStatsSnapshot};
use napi::bindgen_prelude::Either;
use napi::{Env, JsObject, JsTypedArray, Result};
use napi_derive::napi;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use tokio::sync::{Mutex as TokioMutex, Notify, mpsc, oneshot};

/// A uni receive stream's state, shared by its N-API handle and every read
/// or wait the handle started; see [`super::bidi_handle::BidiStreamCore`].
pub struct UniRecvCore {
    /// Authoritative state of the readable half; see [`ReadOwnership`].
    pub(super) read_ownership: ReadOwnership,
    /// Runtime for the lazily-spawned read bridge (see [`BridgeRuntime`]).
    pub(super) bridge_runtime: BridgeRuntime,
    /// Bytes delivered to JS by deferred-direct reads (sink offset base).
    pub(super) direct_bytes_consumed: AtomicU64,
    /// Opened native sink, if any (RFC_STREAM_SINK).
    pub(super) sink: Mutex<Option<Arc<ActiveSink>>>,
    pub(super) read_rx: Mutex<Option<Arc<TokioMutex<mpsc::Receiver<StreamChunk>>>>>,
    pub(super) stop_tx: std::sync::Mutex<Option<oneshot::Sender<u32>>>,
    pub(super) deferred_recv: Mutex<Option<(wtransport::RecvStream, StreamGuard)>>,
    /// Terminal event a batch consumed while still holding bytes; see
    /// [`TerminalLatch`].
    pub(super) deferred_terminal: TerminalLatch,
    /// Reservation of the last read, kept while its chunk may still wait in
    /// the readable's queue; see [`ReadHold`].
    pub(super) read_hold: ReadHold,
    /// The STOP_SENDING code, for a direct read that STOP_SENDING aborts.
    pub(super) read_stop_code: AtomicU32,
    pub(super) budget: Mutex<BudgetSlot>,
    pub(super) deferred_read_error_slot: Mutex<Option<ReadErrorSlot>>,
    pub(super) read_abort: Notify,
    pub(super) read_aborted: AtomicBool,
    /// False only for a server-accepted stream still sitting in the accept
    /// queue; set by `mark_delivered` when it is handed to JS.
    pub(super) delivered: AtomicBool,
    pub(super) released: AtomicBool,
    /// Reaches the slot guard after it moved into a bridge task, so a
    /// finalised handle can still mark the stream abandoned.
    pub(super) slot_watch: std::sync::OnceLock<Arc<AtomicBool>>,
}

#[napi]
pub struct ClientUniRecvHandle {
    core: Arc<UniRecvCore>,
}

impl ClientUniRecvHandle {
    pub(super) fn from_core(core: UniRecvCore) -> Self {
        Self {
            core: Arc::new(core),
        }
    }

    /// The state a call's future owns, as the N-API methods take it.
    #[cfg(test)]
    pub(super) fn core(&self) -> Arc<UniRecvCore> {
        Arc::clone(&self.core)
    }
}

impl std::ops::Deref for ClientUniRecvHandle {
    type Target = UniRecvCore;

    fn deref(&self) -> &UniRecvCore {
        &self.core
    }
}

/// See `ClientBidiStreamHandle`'s `Drop`.
impl Drop for ClientUniRecvHandle {
    fn drop(&mut self) {
        mark_abandoned_receive(
            &self.deferred_recv,
            &self.slot_watch,
            !self.delivered.load(Ordering::Acquire)
                || self.released.load(Ordering::Acquire)
                || self.read_aborted.load(Ordering::Acquire),
        );
        stop_undelivered_receive(&self.deferred_recv, self.delivered.load(Ordering::Acquire));
        self.release_live_counter();
    }
}

/// See `ClientBidiStreamHandle`'s methods.
#[napi]
impl ClientUniRecvHandle {
    #[napi(ts_return_type = "Promise<Uint8Array | string | null>")]
    pub fn read(&self, env: Env) -> Result<JsObject> {
        let core = Arc::clone(&self.core);
        env.spawn_settled(STREAM_UNSETTLED, async move {
            Ok(read_outcome(core.read_inner().await))
        })
    }

    #[napi(ts_return_type = "Promise<Uint8Array | string | null>")]
    pub fn read_batch(&self, env: Env, max_bytes: u32) -> Result<JsObject> {
        let core = Arc::clone(&self.core);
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
        let core = Arc::clone(&self.core);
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
        self.open_read_sink_inner(env, sab, opts)
    }

    #[napi]
    pub fn sink_close_begin(&self) -> bool {
        self.sink_close_begin_inner()
    }

    #[napi(ts_return_type = "Promise<boolean>")]
    pub fn sink_wait_exit(&self, env: Env, timeout_ms: f64) -> Result<JsObject> {
        let core = Arc::clone(&self.core);
        env.spawn_settled(STREAM_UNSETTLED, async move {
            Ok(core.sink_wait_exit_inner(timeout_ms).await)
        })
    }

    #[napi]
    pub fn sink_release_buffer(&self, env: Env) -> bool {
        super::sink_release_buffer_common(env, &self.sink)
    }

    #[napi]
    pub fn sink_stats(&self) -> Option<StreamSinkStatsSnapshot> {
        super::sink_stats_common(&self.sink)
    }

    #[napi]
    pub fn stop_sending(&self, code: u32) -> NapiReturn<()> {
        self.stop_sending_inner(code).into_napi()
    }

    #[napi]
    pub fn dispose(&self) -> NapiReturn<()> {
        self.dispose_now();
        Ok(())
    }
}
