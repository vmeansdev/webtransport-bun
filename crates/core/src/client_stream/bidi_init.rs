//! BidiStream constructors and zero-copy discard entrypoint.

use super::*;
use crate::read_ownership::ReadOwnership;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use tokio::sync::Notify;
#[cfg(test)]
use tokio::sync::{Mutex as TokioMutex, mpsc, oneshot};

impl BidiStream {
    #[cfg(test)]
    pub(crate) fn new(
        read_rx: mpsc::Receiver<StreamChunk>,
        write_tx: mpsc::Sender<StreamCmd>,
        stop_tx: oneshot::Sender<u32>,
    ) -> Self {
        LIVE_BIDI_HANDLES.fetch_add(1, Ordering::Relaxed);
        Self::from_core(BidiStreamCore {
            read_ownership: ReadOwnership::bridged(),
            bridge_runtime: BridgeRuntime::server_for_tests(0),
            direct_bytes_consumed: AtomicU64::new(0),
            sink: Mutex::new(None),
            read_rx: Mutex::new(Some(Arc::new(TokioMutex::new(read_rx)))),
            write_tx: Mutex::new(Some(write_tx)),
            lazy_send_stream: Arc::new(Mutex::new(None)),
            idle_send_watch: Mutex::new(None),
            send_slot: Arc::new(Mutex::new(None)),
            deferred_recv: Mutex::new(None),
            deferred_terminal: TerminalLatch::default(),
            read_hold: ReadHold::default(),
            read_stop_code: AtomicU32::new(0),
            stop_tx: std::sync::Mutex::new(Some(stop_tx)),
            budget: Mutex::new(BudgetSlot::None),
            send_budget: Mutex::new(None),
            write_error_slot: Mutex::new(None),
            deferred_read_error_slot: Mutex::new(None),
            read_abort: Notify::new(),
            read_aborted: AtomicBool::new(false),
            finished: AtomicBool::new(false),
            delivered: AtomicBool::new(true),
            released: AtomicBool::new(false),
            slot_watch: std::sync::OnceLock::new(),
            session_over: SessionOver::default(),
        })
    }

    /// Construct an accepted server bidi stream without starting its receive
    /// bridge. The bridge starts on the first `read()` call, so unread streams
    /// remain a small bounded handle rather than retaining a task and scratch
    /// buffer for their entire transport lifetime.
    pub fn new_deferred(
        recv_stream: wtransport::RecvStream,
        send_stream: wtransport::SendStream,
        guard: StreamGuard,
        budget: Option<DeferredStreamBudgetConfig>,
        runtime: BridgeRuntime,
    ) -> Self {
        let session = budget.as_ref().map(|budget| Arc::clone(budget.session()));
        LIVE_BIDI_HANDLES.fetch_add(1, Ordering::Relaxed);
        Self::from_core(BidiStreamCore {
            read_ownership: ReadOwnership::deferred(),
            bridge_runtime: runtime,
            direct_bytes_consumed: AtomicU64::new(0),
            sink: Mutex::new(None),
            read_rx: Mutex::new(None),
            write_tx: Mutex::new(None),
            lazy_send_stream: Arc::new(Mutex::new(Some(send_stream))),
            idle_send_watch: Mutex::new(None),
            send_slot: Arc::new(Mutex::new(Some(guard.share()))),
            deferred_recv: Mutex::new(Some((recv_stream, guard))),
            deferred_terminal: TerminalLatch::default(),
            read_hold: ReadHold::default(),
            read_stop_code: AtomicU32::new(0),
            stop_tx: std::sync::Mutex::new(None),
            budget: Mutex::new(budget.map_or(BudgetSlot::None, BudgetSlot::Deferred)),
            send_budget: Mutex::new(None),
            write_error_slot: Mutex::new(None),
            deferred_read_error_slot: Mutex::new(None),
            read_abort: Notify::new(),
            read_aborted: AtomicBool::new(false),
            finished: AtomicBool::new(false),
            delivered: AtomicBool::new(false),
            released: AtomicBool::new(false),
            slot_watch: std::sync::OnceLock::new(),
            session_over: SessionOver::of(session.as_ref()),
        })
    }

    /// Construct a deferred bidi stream whose budget is already materialized
    /// (client-opened/-accepted and server-created streams size their budget
    /// at open time), pinning lazily-spawned bridges to the given runtime.
    /// Same laziness as `new_deferred`: no task, channel, or scratch buffer
    /// exists until JS first reads or writes.
    pub fn new_deferred_with_budget(
        recv_stream: wtransport::RecvStream,
        send_stream: wtransport::SendStream,
        guard: StreamGuard,
        budget: StreamBudget,
        runtime: BridgeRuntime,
    ) -> Self {
        let session = Arc::clone(&budget.session_metrics);
        LIVE_BIDI_HANDLES.fetch_add(1, Ordering::Relaxed);
        Self::from_core(BidiStreamCore {
            read_ownership: ReadOwnership::deferred(),
            bridge_runtime: runtime,
            direct_bytes_consumed: AtomicU64::new(0),
            sink: Mutex::new(None),
            read_rx: Mutex::new(None),
            write_tx: Mutex::new(None),
            lazy_send_stream: Arc::new(Mutex::new(Some(send_stream))),
            idle_send_watch: Mutex::new(None),
            send_slot: Arc::new(Mutex::new(Some(guard.share()))),
            deferred_recv: Mutex::new(Some((recv_stream, guard))),
            deferred_terminal: TerminalLatch::default(),
            read_hold: ReadHold::default(),
            read_stop_code: AtomicU32::new(0),
            stop_tx: std::sync::Mutex::new(None),
            budget: Mutex::new(BudgetSlot::Installed(budget)),
            send_budget: Mutex::new(None),
            write_error_slot: Mutex::new(None),
            deferred_read_error_slot: Mutex::new(None),
            read_abort: Notify::new(),
            read_aborted: AtomicBool::new(false),
            finished: AtomicBool::new(false),
            delivered: AtomicBool::new(true),
            released: AtomicBool::new(false),
            slot_watch: std::sync::OnceLock::new(),
            session_over: SessionOver::of(Some(&session)),
        })
    }

    /// Consume a deferred server receive stream to EOF without creating a
    /// JavaScript stream bridge. This is used by bounded load/evidence drains
    /// that need acceptance and delivery accounting but do not need payloads.
    /// Reading to EOF is important: dropping the QUIC handle early resets the
    /// peer and turns an otherwise successful stream into a delivery error.
    pub(crate) async fn discard_incoming(
        &mut self,
        scratch: &mut [u8],
    ) -> std::result::Result<(), crate::stream_fault::DiscardFault> {
        let pending = self
            .deferred_recv
            .lock()
            .map_err(|_| crate::stream_fault::DiscardFault::DeferredLockPoisoned)?
            .take();
        let mut result = Ok(());
        if let Some((recv_stream, _guard)) = pending {
            result = discard_recv_stream(recv_stream, scratch).await;
        }
        // The drain has nothing to answer: end the reply with a FIN here
        // rather than leave it to how the disposal below ends the half.
        if let Ok(mut lazy) = self.lazy_send_stream.lock()
            && let Some(mut send) = lazy.take()
        {
            let _ = send.quic_stream_mut().finish();
        }
        self.dispose_now();
        result
    }
}
