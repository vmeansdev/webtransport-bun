//! UniRecvStream constructors, lazy read-bridge startup, and disposal.

use super::*;
use crate::error::{WtError, WtResult};
use crate::read_ownership::ReadOwnership;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use tokio::sync::Notify;
#[cfg(test)]
use tokio::sync::{mpsc, oneshot};

impl UniRecvStream {
    // Read-only handle: the recv bridge owns the budget and each buffered
    // StreamChunk carries its own reservation, so the handle does not retain one.
    #[cfg(test)]
    pub(crate) fn new(read_rx: mpsc::Receiver<StreamChunk>, stop_tx: oneshot::Sender<u32>) -> Self {
        LIVE_UNI_RECV_HANDLES.fetch_add(1, Ordering::Relaxed);
        Self::from_core(UniRecvCore {
            read_ownership: ReadOwnership::bridged(),
            bridge_runtime: BridgeRuntime::server_for_tests(0),
            direct_bytes_consumed: AtomicU64::new(0),
            sink: Mutex::new(None),
            read_rx: Mutex::new(Some(std::sync::Arc::new(tokio::sync::Mutex::new(read_rx)))),
            stop_tx: std::sync::Mutex::new(Some(stop_tx)),
            deferred_recv: Mutex::new(None),
            deferred_terminal: TerminalLatch::default(),
            read_hold: ReadHold::default(),
            read_stop_code: AtomicU32::new(0),
            budget: Mutex::new(BudgetSlot::None),
            deferred_read_error_slot: Mutex::new(None),
            read_abort: Notify::new(),
            read_aborted: AtomicBool::new(false),
            delivered: AtomicBool::new(true),
            released: AtomicBool::new(false),
            slot_watch: std::sync::OnceLock::new(),
            session_over: SessionOver::default(),
        })
    }

    /// Construct an accepted server uni stream without starting its receive
    /// bridge. The bridge starts only when the application calls `read()`.
    pub fn new_deferred(
        recv_stream: wtransport::RecvStream,
        guard: StreamGuard,
        budget: Option<DeferredStreamBudgetConfig>,
        runtime: BridgeRuntime,
    ) -> Self {
        let session = budget.as_ref().map(|budget| Arc::clone(budget.session()));
        LIVE_UNI_RECV_HANDLES.fetch_add(1, Ordering::Relaxed);
        Self::from_core(UniRecvCore {
            read_ownership: ReadOwnership::deferred(),
            bridge_runtime: runtime,
            direct_bytes_consumed: AtomicU64::new(0),
            sink: Mutex::new(None),
            read_rx: Mutex::new(None),
            stop_tx: std::sync::Mutex::new(None),
            deferred_recv: Mutex::new(Some((recv_stream, guard))),
            deferred_terminal: TerminalLatch::default(),
            read_hold: ReadHold::default(),
            read_stop_code: AtomicU32::new(0),
            budget: Mutex::new(budget.map_or(BudgetSlot::None, BudgetSlot::Deferred)),
            deferred_read_error_slot: Mutex::new(None),
            read_abort: Notify::new(),
            read_aborted: AtomicBool::new(false),
            delivered: AtomicBool::new(false),
            released: AtomicBool::new(false),
            slot_watch: std::sync::OnceLock::new(),
            session_over: SessionOver::of(session.as_ref()),
        })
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
        let session = Arc::clone(&budget.session_metrics);
        LIVE_UNI_RECV_HANDLES.fetch_add(1, Ordering::Relaxed);
        Self::from_core(UniRecvCore {
            read_ownership: ReadOwnership::deferred(),
            bridge_runtime: runtime,
            direct_bytes_consumed: AtomicU64::new(0),
            sink: Mutex::new(None),
            read_rx: Mutex::new(None),
            stop_tx: std::sync::Mutex::new(None),
            deferred_recv: Mutex::new(Some((recv_stream, guard))),
            deferred_terminal: TerminalLatch::default(),
            read_hold: ReadHold::default(),
            read_stop_code: AtomicU32::new(0),
            budget: Mutex::new(BudgetSlot::Installed(budget)),
            deferred_read_error_slot: Mutex::new(None),
            read_abort: Notify::new(),
            read_aborted: AtomicBool::new(false),
            delivered: AtomicBool::new(true),
            released: AtomicBool::new(false),
            slot_watch: std::sync::OnceLock::new(),
            session_over: SessionOver::of(Some(&session)),
        })
    }

    /// Consume a deferred server receive stream to EOF without creating a
    /// JavaScript stream bridge. See `BidiStream::discard_incoming`.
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
        self.dispose_now();
        result
    }
}

impl UniRecvCore {
    pub(super) fn dispose_resources(&self) {
        self.read_ownership.mark_consumed();
        fire_sink_stop(&self.sink);
        self.read_aborted.store(true, Ordering::Release);
        self.read_abort.notify_waiters();
        self.read_hold.release();
        if let Ok(mut stop) = self.stop_tx.lock()
            && let Some(tx) = stop.take()
        {
            let _ = tx.send(0);
        }
        if let Ok(mut read) = self.read_rx.lock() {
            read.take();
        }
        if let Ok(mut deferred) = self.deferred_recv.lock() {
            deferred.take();
        }
        if let Ok(mut budget) = self.budget.lock() {
            *budget = BudgetSlot::None;
        }
    }

    pub(super) async fn ensure_deferred_read_bridge(&self) -> WtResult<()> {
        let has_pending = self
            .deferred_recv
            .lock()
            .map_err(|_| WtError::exact("E_INTERNAL: deferred stream lock poisoned"))?
            .is_some();
        if !has_pending {
            return bridge_claim_refused(self.read_ownership.state());
        }

        let permit = acquire_deferred_read_bridge_permit(
            self.bridge_runtime.engine(),
            &self.read_abort,
            &self.read_aborted,
        )
        .await?;
        // Before the claim, so a failure leaves the stream deferred in its
        // slot; after it, a failure ends the readable half rather than leave
        // it marked bridged with no bridge.
        //
        // `installed_budget`, not a bare take: see the bidi twin above.
        let budget = installed_budget(&self.budget)?;
        if let Err(state) = self.read_ownership.begin_bridge() {
            drop(permit);
            return bridge_claim_refused(state);
        }
        let pending = match self.deferred_recv.lock() {
            Ok(mut slot) => slot.take(),
            Err(_) => {
                self.read_ownership.mark_consumed();
                return Err(WtError::exact("E_INTERNAL: deferred stream lock poisoned"));
            }
        };
        let Some((recv_stream, mut guard)) = pending else {
            drop(permit);
            return Ok(());
        };
        let _ = self.slot_watch.set(guard.abandoned_watch());
        let parts = spawn_recv_bridge_on_with_permit(
            self.bridge_runtime.clone(),
            recv_stream,
            Some(guard),
            budget,
            Some(permit),
        );
        install_read_bridge(self.read_bridge_slots(), parts)
            .inspect_err(|_| self.read_ownership.mark_consumed())
    }

    #[cfg(test)]
    pub(crate) async fn start_read_bridge_for_test(&self) -> WtResult<()> {
        self.ensure_deferred_read_bridge().await
    }

    /// Read one ordered load/evidence uni probe without creating a JS wrapper.
    pub(crate) async fn read_native_probe(&self) -> WtResult<Vec<u8>> {
        probe::request(|| self.read_deferred_direct(), true).await
    }

    pub(crate) fn mark_delivered(&self) {
        self.delivered.store(true, Ordering::Release);
    }

    pub(super) fn release_live_counter(&self) {
        if !self.released.swap(true, Ordering::AcqRel) {
            LIVE_UNI_RECV_HANDLES.fetch_sub(1, Ordering::Relaxed);
        }
    }

    /// Release the native resources and the live count.
    pub(super) fn dispose_now(&self) {
        self.dispose_resources();
        self.release_live_counter();
    }
}

impl UniRecvStream {
    /// See `BidiStream::pending_delivery`.
    pub(crate) fn pending_delivery(self) -> Self {
        self.delivered.store(false, Ordering::Release);
        self
    }
}
