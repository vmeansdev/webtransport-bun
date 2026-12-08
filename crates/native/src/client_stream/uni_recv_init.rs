//! ClientUniRecvHandle constructors, lazy read-bridge startup, and disposal.

use super::*;
use crate::read_ownership::ReadOwnership;
use napi::Result;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use tokio::sync::{mpsc, oneshot, Mutex as TokioMutex, Notify};

impl ClientUniRecvHandle {
    // Read-only handle: the recv bridge owns the budget and each buffered
    // StreamChunk carries its own reservation, so the handle does not retain one.
    pub fn new(read_rx: mpsc::Receiver<StreamChunk>, stop_tx: oneshot::Sender<u32>) -> Self {
        LIVE_UNI_RECV_HANDLES.fetch_add(1, Ordering::Relaxed);
        Self {
            read_ownership: ReadOwnership::bridged(),
            bridge_runtime: BridgeRuntime::Server,
            direct_bytes_consumed: AtomicU64::new(0),
            sink: Mutex::new(None),
            read_rx: Mutex::new(Some(Arc::new(TokioMutex::new(read_rx)))),
            stop_tx: std::sync::Mutex::new(Some(stop_tx)),
            read_error_slot: None,
            deferred_recv: Mutex::new(None),
            deferred_terminal: TerminalLatch::default(),
            budget: Mutex::new(None),
            deferred_budget: Mutex::new(None),
            deferred_read_error_slot: Mutex::new(None),
            read_abort: Notify::new(),
            read_aborted: AtomicBool::new(false),
            delivered: AtomicBool::new(true),
            released: AtomicBool::new(false),
            slot_watch: std::sync::OnceLock::new(),
        }
    }

    #[cfg(test)]
    pub(crate) fn new_with_slot(
        read_rx: mpsc::Receiver<StreamChunk>,
        stop_tx: oneshot::Sender<u32>,
        read_error_slot: Option<ReadErrorSlot>,
    ) -> Self {
        LIVE_UNI_RECV_HANDLES.fetch_add(1, Ordering::Relaxed);
        Self {
            read_ownership: ReadOwnership::bridged(),
            bridge_runtime: BridgeRuntime::Server,
            direct_bytes_consumed: AtomicU64::new(0),
            sink: Mutex::new(None),
            read_rx: Mutex::new(Some(Arc::new(TokioMutex::new(read_rx)))),
            stop_tx: std::sync::Mutex::new(Some(stop_tx)),
            read_error_slot,
            deferred_recv: Mutex::new(None),
            deferred_terminal: TerminalLatch::default(),
            budget: Mutex::new(None),
            deferred_budget: Mutex::new(None),
            deferred_read_error_slot: Mutex::new(None),
            read_abort: Notify::new(),
            read_aborted: AtomicBool::new(false),
            delivered: AtomicBool::new(true),
            released: AtomicBool::new(false),
            slot_watch: std::sync::OnceLock::new(),
        }
    }

    /// Construct an accepted server uni stream without starting its receive
    /// bridge. The bridge starts only when the application calls `read()`.
    pub fn new_deferred(
        recv_stream: wtransport::RecvStream,
        guard: StreamGuard,
        budget: Option<DeferredStreamBudgetConfig>,
    ) -> Self {
        LIVE_UNI_RECV_HANDLES.fetch_add(1, Ordering::Relaxed);
        Self {
            read_ownership: ReadOwnership::deferred(),
            bridge_runtime: BridgeRuntime::Server,
            direct_bytes_consumed: AtomicU64::new(0),
            sink: Mutex::new(None),
            read_rx: Mutex::new(None),
            stop_tx: std::sync::Mutex::new(None),
            read_error_slot: None,
            deferred_recv: Mutex::new(Some((recv_stream, guard))),
            deferred_terminal: TerminalLatch::default(),
            budget: Mutex::new(None),
            deferred_budget: Mutex::new(budget),
            deferred_read_error_slot: Mutex::new(None),
            read_abort: Notify::new(),
            read_aborted: AtomicBool::new(false),
            delivered: AtomicBool::new(false),
            released: AtomicBool::new(false),
            slot_watch: std::sync::OnceLock::new(),
        }
    }

    /// Construct a deferred incoming uni stream whose budget is already
    /// materialized (client-accepted streams size their budget at accept
    /// time), pinning the lazily-spawned read bridge to the given runtime.
    pub fn new_deferred_with_budget(
        recv_stream: wtransport::RecvStream,
        guard: StreamGuard,
        budget: StreamBudget,
        runtime: BridgeRuntime,
    ) -> Self {
        LIVE_UNI_RECV_HANDLES.fetch_add(1, Ordering::Relaxed);
        Self {
            read_ownership: ReadOwnership::deferred(),
            bridge_runtime: runtime,
            direct_bytes_consumed: AtomicU64::new(0),
            sink: Mutex::new(None),
            read_rx: Mutex::new(None),
            stop_tx: std::sync::Mutex::new(None),
            read_error_slot: None,
            deferred_recv: Mutex::new(Some((recv_stream, guard))),
            deferred_terminal: TerminalLatch::default(),
            budget: Mutex::new(Some(budget)),
            deferred_budget: Mutex::new(None),
            deferred_read_error_slot: Mutex::new(None),
            read_abort: Notify::new(),
            read_aborted: AtomicBool::new(false),
            delivered: AtomicBool::new(true),
            released: AtomicBool::new(false),
            slot_watch: std::sync::OnceLock::new(),
        }
    }

    /// Consume a deferred server receive stream to EOF without creating a
    /// JavaScript stream bridge. See `ClientBidiStreamHandle::discard_incoming`.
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

    pub(super) fn dispose_resources(&self) {
        self.read_ownership.mark_consumed();
        fire_sink_stop(&self.sink);
        self.read_aborted.store(true, Ordering::Release);
        self.read_abort.notify_waiters();
        if let Ok(mut stop) = self.stop_tx.lock() {
            if let Some(tx) = stop.take() {
                let _ = tx.send(0);
            }
        }
        if let Ok(mut read) = self.read_rx.lock() {
            read.take();
        }
        if let Ok(mut deferred) = self.deferred_recv.lock() {
            deferred.take();
        }
        if let Ok(mut budget) = self.budget.lock() {
            budget.take();
        }
        if let Ok(mut budget) = self.deferred_budget.lock() {
            budget.take();
        }
    }

    pub(super) async fn ensure_deferred_read_bridge(&self) -> Result<()> {
        let has_pending = self
            .deferred_recv
            .lock()
            .map_err(|_| napi::Error::from_reason("E_INTERNAL: deferred stream lock poisoned"))?
            .is_some();
        if !has_pending {
            return Ok(());
        }

        let permit =
            acquire_deferred_read_bridge_permit(&self.read_abort, &self.read_aborted).await?;
        let pending = self
            .deferred_recv
            .lock()
            .map_err(|_| napi::Error::from_reason("E_INTERNAL: deferred stream lock poisoned"))?
            .take();
        let Some((recv_stream, mut guard)) = pending else {
            drop(permit);
            return Ok(());
        };
        let _ = self.slot_watch.set(guard.abandoned_watch());
        // `installed_budget`, not a bare take: see the bidi twin above.
        let budget = installed_budget(&self.budget, &self.deferred_budget)?;
        let (read_rx, stop_tx, read_error_slot) = spawn_uni_recv_bridge_on_with_permit(
            self.bridge_runtime.get(),
            recv_stream,
            Some(guard),
            budget,
            Some(permit),
        );
        self.read_rx
            .lock()
            .map_err(|_| napi::Error::from_reason("E_INTERNAL: stream read lock poisoned"))?
            .replace(Arc::new(TokioMutex::new(read_rx)));
        self.stop_tx
            .lock()
            .map_err(|_| napi::Error::from_reason("E_INTERNAL: stream stop lock poisoned"))?
            .replace(stop_tx);
        self.deferred_read_error_slot
            .lock()
            .map_err(|_| napi::Error::from_reason("E_INTERNAL: deferred error lock poisoned"))?
            .replace(read_error_slot.expect("receive bridge always has an error slot"));
        self.read_ownership.mark_bridged();
        Ok(())
    }

    /// Read one ordered load/evidence uni probe without creating a JS wrapper.
    pub(crate) async fn read_native_probe(
        &self,
    ) -> Result<Option<crate::payload_buffer::PayloadBuffer>> {
        Ok(self.read_deferred_direct().await?.flatten())
    }

    /// See `ClientBidiStreamHandle::pending_delivery`.
    pub(crate) fn pending_delivery(self) -> Self {
        self.delivered.store(false, Ordering::Release);
        self
    }

    pub(crate) fn mark_delivered(&self) {
        self.delivered.store(true, Ordering::Release);
    }

    pub(super) fn release_live_counter(&self) {
        if !self.released.swap(true, Ordering::AcqRel) {
            LIVE_UNI_RECV_HANDLES.fetch_sub(1, Ordering::Relaxed);
        }
    }
}
