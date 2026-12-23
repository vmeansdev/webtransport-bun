//! A bidirectional stream: its shared state, and the owner whose drop lets it go.

use super::*;
use crate::read_ownership::ReadOwnership;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use tokio::sync::{Mutex as TokioMutex, Notify, mpsc, oneshot};

/// A bidi stream's state, shared by its owner and every read, write
/// or wait it started: each owns an `Arc` of it, so one still
/// running when the host drops the stream (a Node worker terminated with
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
    pub sink: Mutex<Option<Arc<ActiveSink>>>,
    pub(super) read_rx: Mutex<Option<Arc<TokioMutex<mpsc::Receiver<StreamChunk>>>>>,
    pub(super) write_tx: Mutex<Option<mpsc::Sender<StreamCmd>>>,
    pub(super) lazy_send_stream: LazySend,
    /// Dropped to end the idle send half's watcher; see
    /// [`BidiStream::watch_idle_send_half`].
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
    /// What the session's end changes for this stream.
    pub(super) session_over: SessionOver,
}

/// Owns one bidi stream. A language binding wraps it; dropping it is the
/// application letting go of the stream.
pub struct BidiStream {
    core: Arc<BidiStreamCore>,
}

impl BidiStream {
    pub(super) fn from_core(core: BidiStreamCore) -> Self {
        Self {
            core: Arc::new(core),
        }
    }

    /// The state a call's future owns, so it outlives this owner.
    pub fn core(&self) -> Arc<BidiStreamCore> {
        Arc::clone(&self.core)
    }
}

impl std::ops::Deref for BidiStream {
    type Target = BidiStreamCore;

    fn deref(&self) -> &BidiStreamCore {
        &self.core
    }
}

/// Letting go counts even while a call the owner started still holds the core.
impl Drop for BidiStream {
    fn drop(&mut self) {
        let dealt_with = !self.delivered.load(Ordering::Acquire)
            || self.released.load(Ordering::Acquire)
            || self.session_over.is_releasing();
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
        if self.session_is_over() {
            return self.dispose();
        }
        end_unfinished_lazy_send(
            &self.lazy_send_stream,
            self.delivered.load(Ordering::Acquire),
        );
        stop_undelivered_receive(&self.deferred_recv, self.delivered.load(Ordering::Acquire));
        self.release_live_counter();
    }
}
