//! ClientBidiStreamHandle constructors and zero-copy discard entrypoint.

use super::*;
use crate::read_ownership::ReadOwnership;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
#[cfg(test)]
use std::sync::Arc;
use std::sync::Mutex;
use tokio::sync::Notify;
#[cfg(test)]
use tokio::sync::{mpsc, oneshot, Mutex as TokioMutex};

impl ClientBidiStreamHandle {
    #[cfg(test)]
    pub(crate) fn new(
        read_rx: mpsc::Receiver<StreamChunk>,
        write_tx: mpsc::Sender<StreamCmd>,
        stop_tx: oneshot::Sender<u32>,
    ) -> Self {
        LIVE_BIDI_HANDLES.fetch_add(1, Ordering::Relaxed);
        Self {
            read_ownership: ReadOwnership::bridged(),
            bridge_runtime: BridgeRuntime::Server,
            direct_bytes_consumed: AtomicU64::new(0),
            sink: Mutex::new(None),
            read_rx: Mutex::new(Some(Arc::new(TokioMutex::new(read_rx)))),
            write_tx: Mutex::new(Some(write_tx)),
            lazy_send_stream: Mutex::new(None),
            deferred_recv: Mutex::new(None),
            deferred_terminal: TerminalLatch::default(),
            stop_tx: std::sync::Mutex::new(Some(stop_tx)),
            budget: Mutex::new(None),
            send_budget: Mutex::new(None),
            deferred_budget: Mutex::new(None),
            write_error_slot: Mutex::new(None),
            read_error_slot: None,
            deferred_read_error_slot: Mutex::new(None),
            read_abort: Notify::new(),
            read_aborted: AtomicBool::new(false),
            finished: AtomicBool::new(false),
            delivered: AtomicBool::new(true),
            released: AtomicBool::new(false),
            slot_watch: std::sync::OnceLock::new(),
        }
    }

    #[cfg(test)]
    pub(crate) fn new_with_budget(
        read_rx: mpsc::Receiver<StreamChunk>,
        write_tx: mpsc::Sender<StreamCmd>,
        stop_tx: oneshot::Sender<u32>,
        budget: Option<StreamBudget>,
    ) -> Self {
        Self::new_with_budget_and_slot(read_rx, write_tx, stop_tx, budget, None, None)
    }

    #[cfg(test)]
    pub(crate) fn new_with_budget_and_slot(
        read_rx: mpsc::Receiver<StreamChunk>,
        write_tx: mpsc::Sender<StreamCmd>,
        stop_tx: oneshot::Sender<u32>,
        budget: Option<StreamBudget>,
        write_error_slot: Option<WriteErrorSlot>,
        read_error_slot: Option<ReadErrorSlot>,
    ) -> Self {
        LIVE_BIDI_HANDLES.fetch_add(1, Ordering::Relaxed);
        Self {
            read_ownership: ReadOwnership::bridged(),
            bridge_runtime: BridgeRuntime::Server,
            direct_bytes_consumed: AtomicU64::new(0),
            sink: Mutex::new(None),
            read_rx: Mutex::new(Some(Arc::new(TokioMutex::new(read_rx)))),
            write_tx: Mutex::new(Some(write_tx)),
            lazy_send_stream: Mutex::new(None),
            deferred_recv: Mutex::new(None),
            deferred_terminal: TerminalLatch::default(),
            stop_tx: std::sync::Mutex::new(Some(stop_tx)),
            budget: Mutex::new(budget),
            send_budget: Mutex::new(None),
            deferred_budget: Mutex::new(None),
            write_error_slot: Mutex::new(write_error_slot),
            read_error_slot,
            deferred_read_error_slot: Mutex::new(None),
            read_abort: Notify::new(),
            read_aborted: AtomicBool::new(false),
            finished: AtomicBool::new(false),
            delivered: AtomicBool::new(true),
            released: AtomicBool::new(false),
            slot_watch: std::sync::OnceLock::new(),
        }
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
    ) -> Self {
        LIVE_BIDI_HANDLES.fetch_add(1, Ordering::Relaxed);
        Self {
            read_ownership: ReadOwnership::deferred(),
            bridge_runtime: BridgeRuntime::Server,
            direct_bytes_consumed: AtomicU64::new(0),
            sink: Mutex::new(None),
            read_rx: Mutex::new(None),
            write_tx: Mutex::new(None),
            lazy_send_stream: Mutex::new(Some(send_stream)),
            deferred_recv: Mutex::new(Some((recv_stream, guard))),
            deferred_terminal: TerminalLatch::default(),
            stop_tx: std::sync::Mutex::new(None),
            budget: Mutex::new(None),
            send_budget: Mutex::new(None),
            deferred_budget: Mutex::new(budget),
            write_error_slot: Mutex::new(None),
            read_error_slot: None,
            deferred_read_error_slot: Mutex::new(None),
            read_abort: Notify::new(),
            read_aborted: AtomicBool::new(false),
            finished: AtomicBool::new(false),
            delivered: AtomicBool::new(false),
            released: AtomicBool::new(false),
            slot_watch: std::sync::OnceLock::new(),
        }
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
        LIVE_BIDI_HANDLES.fetch_add(1, Ordering::Relaxed);
        Self {
            read_ownership: ReadOwnership::deferred(),
            bridge_runtime: runtime,
            direct_bytes_consumed: AtomicU64::new(0),
            sink: Mutex::new(None),
            read_rx: Mutex::new(None),
            write_tx: Mutex::new(None),
            lazy_send_stream: Mutex::new(Some(send_stream)),
            deferred_recv: Mutex::new(Some((recv_stream, guard))),
            deferred_terminal: TerminalLatch::default(),
            stop_tx: std::sync::Mutex::new(None),
            budget: Mutex::new(Some(budget)),
            send_budget: Mutex::new(None),
            deferred_budget: Mutex::new(None),
            write_error_slot: Mutex::new(None),
            read_error_slot: None,
            deferred_read_error_slot: Mutex::new(None),
            read_abort: Notify::new(),
            read_aborted: AtomicBool::new(false),
            finished: AtomicBool::new(false),
            delivered: AtomicBool::new(true),
            released: AtomicBool::new(false),
            slot_watch: std::sync::OnceLock::new(),
        }
    }

    /// Consume a deferred server receive stream to EOF without creating a
    /// JavaScript stream bridge. This is used by bounded load/evidence drains
    /// that need acceptance and delivery accounting but do not need payloads.
    /// Reading to EOF is important: dropping the QUIC handle early resets the
    /// peer and turns an otherwise successful stream into a delivery error.
    pub async fn discard_incoming(
        &mut self,
        scratch: &mut [u8],
    ) -> std::result::Result<(), String> {
        let pending = self
            .deferred_recv
            .lock()
            .map_err(|_| "E_INTERNAL: deferred stream lock poisoned".to_string())?
            .take();
        let mut result = Ok(());
        if let Some((recv_stream, _guard)) = pending {
            result = discard_recv_stream(recv_stream, scratch).await;
        }
        self.dispose_resources();
        self.release_live_counter();
        result
    }
}
