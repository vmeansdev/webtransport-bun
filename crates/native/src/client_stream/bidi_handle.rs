//! Bidirectional stream N-API handle struct, Drop, and thin N-API method surface.

use super::*;
use crate::error::WtResult;
use crate::napi_error::{IntoNapi, NapiReturn};
use crate::payload_buffer::Delivered;
use crate::promise_napi::SpawnSettled;
use crate::read_ownership::ReadOwnership;
use crate::stream_sink::{NativeStreamSinkOptions, StreamSinkOpenInfo, StreamSinkStatsSnapshot};
use napi::bindgen_prelude::Either;
use napi::{Env, JsObject, JsTypedArray, Result};
use napi_derive::napi;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use tokio::sync::{Mutex as TokioMutex, Notify, mpsc, oneshot};

/// A bidi stream's state, shared by its N-API handle and every read, write
/// or wait the handle started: each owns an `Arc` of it, so one still
/// running when the host finalizes the handle (a Node worker terminated with
/// the call in flight) never reads freed memory.
pub struct BidiStreamCore {
    /// Authoritative state of the readable half; the deferred/bridge slots
    /// below are storage, this gate decides which path a read takes.
    pub(super) read_ownership: ReadOwnership,
    /// Runtime for lazily-spawned read/write bridges (see [`BridgeRuntime`]).
    pub(super) bridge_runtime: BridgeRuntime,
    /// Bytes delivered to JS by deferred-direct reads (sink offset base).
    pub(super) direct_bytes_consumed: AtomicU64,
    /// Opened native sink, if any (RFC_STREAM_SINK).
    pub(super) sink: Mutex<Option<Arc<ActiveSink>>>,
    pub(super) read_rx: Mutex<Option<Arc<TokioMutex<mpsc::Receiver<StreamChunk>>>>>,
    pub(super) write_tx: Mutex<Option<mpsc::Sender<StreamCmd>>>,
    pub(super) lazy_send_stream: LazySend,
    /// Dropped to end the idle send half's watcher; see
    /// [`ClientBidiStreamHandle::watch_idle_send_half`].
    pub(super) idle_send_watch: Mutex<Option<oneshot::Sender<()>>>,
    /// The send half's share of the stream slot (the receive half holds the
    /// other). Emptied when the send half ends: by its write bridge, by a
    /// reset while it is lazy, or by `dispose`.
    pub(super) send_slot: SendSlot,
    pub(super) deferred_recv: Mutex<Option<(wtransport::RecvStream, StreamGuard)>>,
    /// Terminal event a batch consumed while still holding bytes; see
    /// [`TerminalLatch`].
    pub(super) deferred_terminal: TerminalLatch,
    /// Reservation of the last read, kept while its chunk may still wait in
    /// the readable's queue; see [`ReadHold`].
    pub(super) read_hold: ReadHold,
    /// The STOP_SENDING code, for a direct read that STOP_SENDING aborts.
    pub(super) read_stop_code: AtomicU32,
    pub(super) stop_tx: std::sync::Mutex<Option<oneshot::Sender<u32>>>,
    pub(super) budget: Mutex<BudgetSlot>,
    /// Send-direction budget, derived from `budget` on the first write.
    pub(super) send_budget: Mutex<Option<StreamBudget>>,
    pub(super) write_error_slot: Mutex<Option<WriteErrorSlot>>,
    pub(super) deferred_read_error_slot: Mutex<Option<ReadErrorSlot>>,
    /// Wakes a pending napi `read()` when JS resets/stops the readable half.
    /// The channel receiver alone is insufficient here: the bridge can still
    /// own its sender while the pending read's future holds the core.
    pub(super) read_abort: Notify,
    pub(super) read_aborted: AtomicBool,
    /// Set once finish/reset is issued so a subsequent write is rejected
    /// deterministically (a closed stream never accepts more data), instead of
    /// racing into the channel behind the FIN.
    pub(super) finished: AtomicBool,
    /// False only for a server-accepted stream still sitting in the accept
    /// queue; set by `mark_delivered` when it is handed to JS. Decides whether
    /// dropping the handle may abort an untouched send half.
    pub(super) delivered: AtomicBool,
    /// Set once `dispose()` releases the native resources. The N-API wrapper
    /// can outlive its transport use until JS finalization, so resource release
    /// and the live-handle diagnostic must be idempotent.
    pub(super) released: AtomicBool,
    /// Reaches the slot guard after it moved into a bridge task, so a
    /// finalised handle can still mark the stream abandoned.
    pub(super) slot_watch: std::sync::OnceLock<Arc<AtomicBool>>,
}

#[napi]
pub struct ClientBidiStreamHandle {
    core: Arc<BidiStreamCore>,
}

impl ClientBidiStreamHandle {
    pub(super) fn from_core(core: BidiStreamCore) -> Self {
        Self {
            core: Arc::new(core),
        }
    }

    /// The state a call's future owns, as the N-API methods take it.
    #[cfg(test)]
    pub(super) fn core(&self) -> Arc<BidiStreamCore> {
        Arc::clone(&self.core)
    }
}

impl std::ops::Deref for ClientBidiStreamHandle {
    type Target = BidiStreamCore;

    fn deref(&self) -> &BidiStreamCore {
        &self.core
    }
}

/// Finalizing the handle is JavaScript letting go of the stream, even while
/// a call it started still holds the core.
impl Drop for ClientBidiStreamHandle {
    fn drop(&mut self) {
        let dealt_with =
            !self.delivered.load(Ordering::Acquire) || self.released.load(Ordering::Acquire);
        mark_abandoned_receive(
            &self.deferred_recv,
            &self.slot_watch,
            dealt_with || self.read_aborted.load(Ordering::Acquire),
        );
        if !dealt_with
            && !self.finished.load(Ordering::Acquire)
            && let Ok(mut slot) = self.send_slot.lock()
            && let Some(slot) = slot.as_mut()
        {
            slot.mark_abandoned();
        }
        end_unfinished_lazy_send(
            &self.lazy_send_stream,
            self.delivered.load(Ordering::Acquire),
        );
        stop_undelivered_receive(&self.deferred_recv, self.delivered.load(Ordering::Acquire));
        self.release_live_counter();
    }
}

/// What a stream promise rejects with when its task ends without settling it.
pub(super) const STREAM_UNSETTLED: &str = "E_INTERNAL: stream operation ended unsettled";

/// The read, write and wait methods resolve as the `async fn` methods they
/// were did; each runs a future that owns the core and settles through
/// promise_napi, so a worker torn down with one in flight leaves both intact.
#[napi]
impl ClientBidiStreamHandle {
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

    #[napi(
        ts_args_type = "chunk: Buffer",
        ts_return_type = "Promise<string | null>"
    )]
    pub fn write(&self, env: Env, chunk: WriteChunk) -> Result<JsObject> {
        let core = Arc::clone(&self.core);
        let bytes = chunk.into_vec();
        env.spawn_settled(STREAM_UNSETTLED, async move {
            Ok(error_reason(core.write_bytes(bytes).await))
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

    /// Reset the send half (RESET_STREAM) and nothing else: the receive half
    /// keeps delivering until it ends or `stop_sending` stops it, as a W3C
    /// `writable.abort()` requires. Callers tearing down the whole stream
    /// call `stop_sending` as well, or `dispose`.
    #[napi]
    pub fn reset(&self, code: u32) -> NapiReturn<()> {
        self.reset_inner(code).into_napi()
    }

    #[napi]
    pub fn stop_sending(&self, code: u32) -> NapiReturn<()> {
        self.stop_sending_inner(code).into_napi()
    }

    #[napi]
    pub fn finish(&self) -> NapiReturn<()> {
        self.finish_inner().into_napi()
    }

    #[napi(ts_return_type = "Promise<string | null>")]
    pub fn finish_wait(&self, env: Env) -> Result<JsObject> {
        let core = Arc::clone(&self.core);
        env.spawn_settled(STREAM_UNSETTLED, async move {
            Ok(error_reason(core.finish_wait_inner().await))
        })
    }

    #[napi]
    pub fn dispose(&self) -> NapiReturn<()> {
        self.dispose_now();
        Ok(())
    }
}

/// A read's resolve value: the payload, null at the end, or the error code.
/// Reads never reject.
pub(super) fn read_outcome<T: Delivered>(
    result: WtResult<Option<T>>,
) -> Option<Either<T::Payload, String>> {
    match result {
        Ok(Some(value)) => Some(Either::A(value.into())),
        Ok(None) => None,
        Err(error) => Some(Either::B(error.to_string())),
    }
}

/// A write's or finish's resolve value: null on success, else the error code.
pub(super) fn error_reason(result: WtResult<()>) -> Option<String> {
    result.err().map(|error| error.to_string())
}
