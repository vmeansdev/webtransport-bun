//! A unidirectional receive stream: its shared state, and its owner.

use super::*;
use crate::read_ownership::ReadOwnership;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use tokio::sync::{Mutex as TokioMutex, Notify, mpsc, oneshot};

/// A uni receive stream's state, shared by its owner and every read
/// or wait it started; see [`super::bidi_handle::BidiStreamCore`].
pub struct UniRecvCore {
    /// Authoritative state of the readable half; see [`ReadOwnership`].
    pub(super) read_ownership: ReadOwnership,
    /// Runtime for the lazily-spawned read bridge (see [`BridgeRuntime`]).
    pub(super) bridge_runtime: BridgeRuntime,
    /// Bytes delivered to JS by deferred-direct reads (sink offset base).
    pub(super) direct_bytes_consumed: AtomicU64,
    /// Opened native sink, if any (RFC_STREAM_SINK).
    pub sink: Mutex<Option<Arc<ActiveSink>>>,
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
    /// What the session's end changes for this stream.
    pub(super) session_over: SessionOver,
}

/// Owns one incoming uni stream; see [`BidiStream`].
pub struct UniRecvStream {
    core: Arc<UniRecvCore>,
}

impl UniRecvStream {
    pub(super) fn from_core(core: UniRecvCore) -> Self {
        Self {
            core: Arc::new(core),
        }
    }

    /// The state a call's future owns, so it outlives this owner.
    pub fn core(&self) -> Arc<UniRecvCore> {
        Arc::clone(&self.core)
    }
}

impl std::ops::Deref for UniRecvStream {
    type Target = UniRecvCore;

    fn deref(&self) -> &UniRecvCore {
        &self.core
    }
}

/// See `BidiStream`'s `Drop`.
impl Drop for UniRecvStream {
    fn drop(&mut self) {
        mark_abandoned_receive(
            &self.deferred_recv,
            &self.slot_watch,
            !self.delivered.load(Ordering::Acquire)
                || self.released.load(Ordering::Acquire)
                || self.session_over.is_releasing()
                || self.read_aborted.load(Ordering::Acquire),
        );
        if self.session_over.is_over(None) {
            return self.dispose();
        }
        stop_undelivered_receive(&self.deferred_recv, self.delivered.load(Ordering::Acquire));
        self.release_live_counter();
    }
}
