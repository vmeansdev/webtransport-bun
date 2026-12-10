//! Bidirectional stream N-API handle struct, Drop, and thin N-API method surface.

use super::*;
use crate::error::WtResult;
use crate::read_ownership::ReadOwnership;
use crate::stream_sink::{NativeStreamSinkOptions, StreamSinkOpenInfo, StreamSinkStatsSnapshot};
use napi::bindgen_prelude::{Buffer, Either};
use napi::{Env, JsTypedArray};
use napi_derive::napi;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use tokio::sync::{mpsc, oneshot, Mutex as TokioMutex, Notify};

#[napi]
pub struct ClientBidiStreamHandle {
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
    pub(super) budget: Mutex<Option<StreamBudget>>,
    /// Send-direction budget, derived from `budget` on the first write.
    pub(super) send_budget: Mutex<Option<StreamBudget>>,
    pub(super) deferred_budget: Mutex<Option<DeferredStreamBudgetConfig>>,
    pub(super) write_error_slot: Mutex<Option<WriteErrorSlot>>,
    pub(super) read_error_slot: Option<ReadErrorSlot>,
    pub(super) deferred_read_error_slot: Mutex<Option<ReadErrorSlot>>,
    /// Wakes a pending napi `read()` when JS resets/stops the readable half.
    /// The channel receiver alone is insufficient here: the bridge can still
    /// own its sender while the native handle is retained by the async napi
    /// method future.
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

impl Drop for ClientBidiStreamHandle {
    fn drop(&mut self) {
        let dealt_with =
            !self.delivered.load(Ordering::Acquire) || self.released.load(Ordering::Acquire);
        mark_abandoned_receive(
            &self.deferred_recv,
            &self.slot_watch,
            dealt_with || self.read_aborted.load(Ordering::Acquire),
        );
        if !dealt_with && !self.finished.load(Ordering::Acquire) {
            if let Ok(mut slot) = self.send_slot.lock() {
                if let Some(slot) = slot.as_mut() {
                    slot.mark_abandoned();
                }
            }
        }
        reset_unfinished_lazy_send(
            &self.lazy_send_stream,
            self.delivered.load(Ordering::Acquire),
        );
        stop_undelivered_receive(&self.deferred_recv, self.delivered.load(Ordering::Acquire));
        self.release_live_counter();
    }
}

#[napi]
impl ClientBidiStreamHandle {
    #[napi]
    pub async fn read(&self) -> Option<Either<crate::payload_buffer::PayloadBuffer, String>> {
        match self.read_inner().await {
            Ok(Some(buf)) => Some(Either::A(buf)),
            Ok(None) => None,
            Err(error) => Some(Either::B(error.reason.clone())),
        }
    }

    #[napi]
    pub async fn read_batch(&self, max_bytes: u32) -> Option<Either<CoalescedChunks, String>> {
        match self.read_batch_inner(max_bytes).await {
            Ok(Some(batch)) => Some(Either::A(batch)),
            Ok(None) => None,
            Err(error) => Some(Either::B(error.reason.clone())),
        }
    }

    #[napi]
    pub async fn feed_read_group(&self, group_id: u32, key: u32, max_bytes: u32) -> Option<String> {
        self.feed_read_group_inner(group_id, key, max_bytes).await
    }

    #[napi]
    pub async fn write(&self, chunk: Buffer) -> Option<String> {
        match self.write_inner(chunk).await {
            Ok(()) => None,
            Err(error) => Some(error.reason.clone()),
        }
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

    #[napi]
    pub async fn sink_wait_exit(&self, timeout_ms: f64) -> bool {
        self.sink_wait_exit_inner(timeout_ms).await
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
    pub fn reset(&self, code: u32) -> WtResult<()> {
        self.reset_inner(code)
    }

    #[napi]
    pub fn stop_sending(&self, code: u32) -> WtResult<()> {
        self.stop_sending_inner(code)
    }

    #[napi]
    pub fn finish(&self) -> WtResult<()> {
        self.finish_inner()
    }

    #[napi]
    pub async fn finish_wait(&self) -> Option<String> {
        match self.finish_wait_inner().await {
            Ok(()) => None,
            Err(error) => Some(error.reason.clone()),
        }
    }

    #[napi]
    pub fn dispose(&self) -> WtResult<()> {
        self.dispose_resources();
        self.release_live_counter();
        Ok(())
    }
}
