//! ClientBidiStreamHandle lazy read-bridge startup, sink control, stop_sending, and disposal.

use super::*;
use crate::error::from_reason as wt_from_reason;
use crate::error::WtResult;
use crate::stream_sink::{NativeStreamSinkOptions, StreamSinkOpenInfo};
use napi::{Env, JsTypedArray, Result};
use std::sync::atomic::Ordering;
use std::sync::Arc;
use tokio::sync::Mutex as TokioMutex;

impl ClientBidiStreamHandle {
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
        // `installed_budget`, not a bare `deferred_budget.take()`: handles
        // with an already-materialized budget (client streams, server-created
        // streams) would otherwise hand the bridge an unbudgeted read loop,
        // and materializing through `installed_budget` keeps the handle's
        // copy so a later write shares the same counters.
        let budget = installed_budget(&self.budget, &self.deferred_budget)?;
        let (read_rx, stop_tx, read_error_slot) = spawn_recv_bridge_on_with_permit(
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
        if stop_bridge_started_after_abort(&self.stop_tx, &self.read_aborted, &self.read_stop_code)
        {
            return Err(crate::error::from_reason("E_STREAM_RESET"));
        }
        self.read_ownership.mark_bridged();
        Ok(())
    }

    pub(super) fn dispose_resources(&self) {
        self.read_ownership.mark_consumed();
        fire_sink_stop(&self.sink);
        self.finished.store(true, Ordering::Release);
        if let Some(state) = self.write_state() {
            state.cancel_enqueues();
        }
        self.abort_read();
        if let Ok(mut stop) = self.stop_tx.lock() {
            if let Some(tx) = stop.take() {
                let _ = tx.send(0);
            }
        }
        if let Ok(mut write) = self.write_tx.lock() {
            write.take();
        }
        end_unfinished_lazy_send(
            &self.lazy_send_stream,
            self.delivered.load(Ordering::Acquire),
        );
        self.end_idle_send_watch();
        release_send_slot(&self.send_slot);
        if let Ok(mut deferred) = self.deferred_recv.lock() {
            deferred.take();
        }
        if let Ok(mut budget) = self.deferred_budget.lock() {
            budget.take();
        }
        if let Ok(mut budget) = self.budget.lock() {
            budget.take();
        }
        if let Ok(mut budget) = self.send_budget.lock() {
            budget.take();
        }
        if let Ok(mut read) = self.read_rx.lock() {
            read.take();
        }
    }

    /// The accept path calls this when the handle leaves the accept queue for JS.
    /// For a stream a create or accept call is about to return: it is not
    /// the application's until the call hands it to JS (`mark_delivered`).
    /// Dropped before that, by a session closing under the call, it was
    /// never abandoned.
    pub(crate) fn pending_delivery(self) -> Self {
        self.delivered.store(false, Ordering::Release);
        self
    }

    pub(crate) fn mark_delivered(&self) {
        self.delivered.store(true, Ordering::Release);
    }

    pub(super) fn release_live_counter(&self) {
        if !self.released.swap(true, Ordering::AcqRel) {
            LIVE_BIDI_HANDLES.fetch_sub(1, Ordering::Relaxed);
        }
    }

    pub(super) fn open_read_sink_inner(
        &self,
        env: Env,
        sab: JsTypedArray,
        options: NativeStreamSinkOptions,
    ) -> napi::bindgen_prelude::Either<StreamSinkOpenInfo, String> {
        let opened = open_read_sink_common(
            env,
            sab,
            options,
            SinkOpenCtx {
                ownership: &self.read_ownership,
                deferred_recv: &self.deferred_recv,
                deferred_terminal: &self.deferred_terminal,
                direct_bytes_consumed: &self.direct_bytes_consumed,
                sink: &self.sink,
                runtime: self.bridge_runtime,
            },
        );
        self.watch_after_sink_open(&opened);
        opened
    }

    pub(super) fn watch_after_sink_open(
        &self,
        opened: &napi::bindgen_prelude::Either<StreamSinkOpenInfo, String>,
    ) {
        // Only a successful handoff prevents JS reads from observing the end.
        if matches!(opened, napi::bindgen_prelude::Either::A(_)) {
            self.watch_idle_send_half();
        }
    }

    /// Signal the sink task to stop. Returns false when no sink is open.
    pub(super) fn sink_close_begin_inner(&self) -> bool {
        match sink_of(&self.sink) {
            Some(sink) => {
                sink.stop.fire();
                true
            }
            None => false,
        }
    }

    /// Await the sink task's exit (never rejects; false = deadline hit).
    pub(super) async fn sink_wait_exit_inner(&self, timeout_ms: f64) -> bool {
        match sink_of(&self.sink) {
            Some(sink) => wait_sink_exit(sink, timeout_ms).await,
            None => true,
        }
    }

    pub(super) fn stop_sending_inner(&self, code: u32) -> WtResult<()> {
        // Before the abort: a direct read in flight stops its stream with it.
        self.read_stop_code.store(code, Ordering::Release);
        self.read_ownership.mark_consumed();
        fire_sink_stop(&self.sink);
        self.abort_read();
        if let Ok(mut guard) = self.stop_tx.lock() {
            if let Some(tx) = guard.take() {
                if tx.send(code).is_err() {
                    return Err(wt_from_reason("E_SESSION_CLOSED"));
                }
            }
        }
        if let Ok(mut deferred) = self.deferred_recv.lock() {
            if let Some((recv_stream, _guard)) = deferred.take() {
                recv_stream.stop(code);
            }
        }
        self.watch_idle_send_half();
        Ok(())
    }
}
