//! BidiStream lazy read-bridge startup, sink control, stop_sending, and disposal.

use super::*;
use crate::error::from_reason as wt_from_reason;
use crate::error::{WtError, WtResult};
use crate::stream_sink::{ResolvedSinkOptions, SinkOpened, SinkOptions};
use std::sync::Arc;
use std::sync::atomic::Ordering;

impl BidiStreamCore {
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
        // `installed_budget`, not taking the deferred config: handles
        // with an already-materialized budget (client streams, server-created
        // streams) would otherwise hand the bridge an unbudgeted read loop,
        // and materializing through `installed_budget` keeps the handle's
        // copy so a later write shares the same counters.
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

    pub(super) fn dispose_resources(&self) {
        self.read_ownership.mark_consumed();
        fire_sink_stop(&self.sink);
        self.finished.store(true, Ordering::Release);
        if let Some(state) = self.write_state() {
            state.cancel_enqueues();
        }
        self.abort_read();
        if let Ok(mut stop) = self.stop_tx.lock()
            && let Some(tx) = stop.take()
        {
            let _ = tx.send(0);
        }
        // Held across the lazy send's end: a first write (`ensure_write_tx`
        // takes the same two locks in this order) cannot take the stream
        // between the two steps and leave a bridge on a disposed handle.
        // Dispose must finish, so a poisoned lock is recovered.
        let mut write = self
            .write_tx
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        write.take();
        #[cfg(test)]
        if let Some(hook) = AFTER_DISPOSE_TOOK_WRITE_TX.with(std::cell::Cell::take) {
            hook();
        }
        end_unfinished_lazy_send(
            &self.lazy_send_stream,
            self.delivered.load(Ordering::Acquire),
        );
        drop(write);
        self.end_idle_send_watch();
        release_send_slot(&self.send_slot);
        if let Ok(mut deferred) = self.deferred_recv.lock() {
            deferred.take();
        }
        if let Ok(mut budget) = self.budget.lock() {
            *budget = BudgetSlot::None;
        }
        if let Ok(mut budget) = self.send_budget.lock() {
            budget.take();
        }
        if let Ok(mut read) = self.read_rx.lock() {
            read.take();
        }
    }

    pub(crate) fn mark_delivered(&self) {
        self.delivered.store(true, Ordering::Release);
    }

    pub(super) fn release_live_counter(&self) {
        if !self.released.swap(true, Ordering::AcqRel) {
            LIVE_BIDI_HANDLES.fetch_sub(1, Ordering::Relaxed);
        }
    }

    /// Release the native resources and the live count.
    pub(super) fn dispose_now(&self) {
        self.dispose_resources();
        self.release_live_counter();
    }

    /// Open a native read sink on this stream (RFC_STREAM_SINK).
    pub fn open_sink<F: FnOnce() + Send + 'static>(
        &self,
        options: &SinkOptions,
        lend: impl FnOnce(&ResolvedSinkOptions, &Arc<Producer>) -> Result<SinkLease<F>, String>,
    ) -> Result<SinkOpened, String> {
        let opened = open_sink(
            SinkOpenCtx {
                ownership: &self.read_ownership,
                deferred_recv: &self.deferred_recv,
                deferred_terminal: &self.deferred_terminal,
                direct_bytes_consumed: &self.direct_bytes_consumed,
                sink: &self.sink,
                runtime: self.bridge_runtime.clone(),
            },
            options,
            lend,
        );
        self.watch_after_sink_open(&opened);
        opened
    }

    pub(super) fn watch_after_sink_open(&self, opened: &Result<SinkOpened, String>) {
        // Only a successful handoff prevents reads from observing the end.
        if opened.is_ok() {
            self.watch_idle_send_half();
        }
    }

    /// Signal the sink task to stop. Returns false when no sink is open.
    pub fn sink_close_begin_inner(&self) -> bool {
        match sink_of(&self.sink) {
            Some(sink) => {
                sink.stop.fire();
                true
            }
            None => false,
        }
    }

    /// Await the sink task's exit (never rejects; false = deadline hit).
    pub async fn sink_wait_exit_inner(&self, timeout_ms: f64) -> bool {
        match sink_of(&self.sink) {
            Some(sink) => wait_sink_exit(sink, timeout_ms).await,
            None => true,
        }
    }

    /// STOP_SENDING with `code`; nothing once the session is over.
    pub fn stop_sending(&self, code: u32) -> WtResult<()> {
        if self.session_is_over() {
            return Ok(());
        }
        // Before the abort: a direct read in flight stops its stream with it.
        self.read_stop_code.store(code, Ordering::Release);
        self.read_ownership.mark_consumed();
        fire_sink_stop(&self.sink);
        self.abort_read();
        if let Ok(mut guard) = self.stop_tx.lock()
            && let Some(tx) = guard.take()
            && tx.send(code).is_err()
        {
            return Err(wt_from_reason("E_SESSION_CLOSED"));
        }
        if let Ok(mut deferred) = self.deferred_recv.lock()
            && let Some((recv_stream, _guard)) = deferred.take()
        {
            recv_stream.stop(code);
        }
        self.watch_idle_send_half();
        Ok(())
    }
}

impl BidiStream {
    /// The accept path calls this when the handle leaves the accept queue for JS.
    /// For a stream a create or accept call is about to return: it is not
    /// the application's until the call hands it to JS (`mark_delivered`).
    /// Dropped before that, by a session closing under the call, it was
    /// never abandoned.
    pub(crate) fn pending_delivery(self) -> Self {
        self.delivered.store(false, Ordering::Release);
        self
    }
}

#[cfg(test)]
thread_local! {
    /// Test seam: runs once, on the disposing thread, after dispose has taken
    /// `write_tx` and before it ends the lazy send half.
    pub(super) static AFTER_DISPOSE_TOOK_WRITE_TX: std::cell::Cell<Option<Box<dyn FnOnce()>>> =
        const { std::cell::Cell::new(None) };
}
