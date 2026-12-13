//! Unidirectional send stream N-API handle, write backpressure, finish, and reset.

use super::*;
use crate::error::WtResult;
use crate::stream_fault::StreamFault;
use napi::Result;
use napi_derive::napi;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use tokio::sync::{mpsc, oneshot};

#[napi]
pub struct ClientUniSendHandle {
    write_tx: Mutex<Option<mpsc::Sender<StreamCmd>>>,
    budget: Option<StreamBudget>,
    write_error_slot: WriteErrorSlot,
    /// See `ClientBidiStreamHandle::finished`.
    finished: AtomicBool,
    /// False only for a server-created stream the create call has not yet
    /// handed to JS; see `ClientBidiStreamHandle::pending_delivery`.
    delivered: AtomicBool,
    released: AtomicBool,
    /// Reaches the slot guard after it moved into a bridge task, so a
    /// finalised handle can still mark the stream abandoned.
    slot_watch: std::sync::OnceLock<Arc<AtomicBool>>,
}

impl ClientUniSendHandle {
    #[cfg(test)]
    pub(crate) fn new_with_budget(
        write_tx: mpsc::Sender<StreamCmd>,
        budget: Option<StreamBudget>,
    ) -> Self {
        Self::new_with_budget_and_slot(write_tx, budget, None)
    }

    pub(crate) fn new_with_budget_and_slot(
        write_tx: mpsc::Sender<StreamCmd>,
        budget: Option<StreamBudget>,
        write_error_slot: Option<WriteErrorSlot>,
    ) -> Self {
        LIVE_UNI_SEND_HANDLES.fetch_add(1, Ordering::Relaxed);
        let budget = budget.map(|b| b.for_send());
        Self {
            write_tx: Mutex::new(Some(write_tx)),
            budget,
            // A handle built without a bridge (tests) still gets the state a
            // waiting write settles on.
            write_error_slot: write_error_slot
                .unwrap_or_else(|| WriteState::new(BridgeRuntime::Server)),
            finished: AtomicBool::new(false),
            delivered: AtomicBool::new(true),
            released: AtomicBool::new(false),
            slot_watch: std::sync::OnceLock::new(),
        }
    }

    /// Lets the finaliser mark the slot guard, which the write bridge owns.
    /// The stream starts undelivered: the create call marks it when it hands
    /// the handle to JS, so one dropped before that is not counted.
    pub fn watching_slot(self, watch: Arc<AtomicBool>) -> Self {
        let _ = self.slot_watch.set(watch);
        self.delivered.store(false, Ordering::Release);
        self
    }

    pub(crate) fn mark_delivered(&self) {
        self.delivered.store(true, Ordering::Release);
    }

    /// The half is over: set `finished`, then wake a write waiting for send
    /// room so it settles now.
    fn end_half(&self) {
        self.finished.store(true, Ordering::Release);
        self.write_error_slot.ended.notify_waiters();
    }

    fn dispose_resources(&self) {
        self.finished.store(true, Ordering::Release);
        self.write_error_slot.cancel_enqueues();
        if let Ok(mut write) = self.write_tx.lock() {
            write.take();
        }
    }

    fn release_live_counter(&self) {
        if !self.released.swap(true, Ordering::AcqRel) {
            LIVE_UNI_SEND_HANDLES.fetch_sub(1, Ordering::Relaxed);
        }
    }
}

impl Drop for ClientUniSendHandle {
    fn drop(&mut self) {
        // Never finished, reset or disposed: the write bridge holds the slot
        // until this finaliser closes its channel.
        if self.delivered.load(Ordering::Acquire)
            && !self.finished.load(Ordering::Acquire)
            && !self.released.load(Ordering::Acquire)
        {
            if let Some(watch) = self.slot_watch.get() {
                watch.store(true, Ordering::Release);
            }
        }
        self.release_live_counter();
    }
}

#[napi]
impl ClientUniSendHandle {
    /// Never rejects (see read): resolves null on success, the error code
    /// string on failure.
    #[napi]
    pub async fn write(&self, chunk: napi::bindgen_prelude::Buffer) -> Option<String> {
        match self.write_inner(chunk).await {
            Ok(()) => None,
            Err(error) => Some(error.reason.clone()),
        }
    }

    pub(crate) async fn write_inner(&self, chunk: napi::bindgen_prelude::Buffer) -> Result<()> {
        self.write_bytes(chunk.to_vec()).await
    }

    pub(crate) async fn write_bytes(&self, bytes: Vec<u8>) -> Result<()> {
        if self.finished.load(Ordering::Acquire) {
            return Err(ended_half_error(Some(&self.write_error_slot)));
        }
        if let Some(fault) = self.write_error_slot.fault() {
            return Err(fault.into_napi());
        }
        let tx = self
            .write_tx
            .lock()
            .map_err(|_| napi::Error::from_reason("E_INTERNAL: stream write lock poisoned"))?
            .as_ref()
            .cloned()
            .ok_or_else(|| napi::Error::from_reason("E_STREAM_RESET"))?;
        if bytes.is_empty() {
            return Ok(());
        }
        let target = WriteTarget {
            tx: &tx,
            budget: self.budget.as_ref(),
            finished: &self.finished,
            state: &self.write_error_slot,
        };
        admit_write(target, bytes).await
    }

    #[napi]
    pub fn reset(&self, code: u32) -> WtResult<()> {
        self.finished.store(true, Ordering::Release);
        // Out of band: the bridge may be parked in write_all with a full queue.
        self.write_error_slot.abort(code);
        Ok(())
    }

    #[napi]
    pub fn finish(&self) -> WtResult<()> {
        self.end_half();
        let tx = self
            .write_tx
            .lock()
            .ok()
            .and_then(|guard| guard.as_ref().cloned());
        // A write in flight queues the FIN as it ends, or resets the half if
        // it leaves part of itself queued.
        let state = &self.write_error_slot;
        if state.gate.finish(&state.abort) {
            if let Some(tx) = tx {
                state.send_finish(&tx);
            }
        }
        Ok(())
    }

    /// Never rejects (see read): resolves null on success, the error code
    /// string on failure.
    #[napi]
    pub async fn finish_wait(&self) -> Option<String> {
        match self.finish_wait_inner().await {
            Ok(()) => None,
            Err(error) => Some(error.reason.clone()),
        }
    }

    pub(crate) async fn finish_wait_inner(&self) -> Result<()> {
        let _probe_method = await_probe::enter(&await_probe::FINISH_METHOD);
        self.end_half();
        let tx = self
            .write_tx
            .lock()
            .map_err(|_| napi::Error::from_reason("E_INTERNAL: stream write lock poisoned"))?
            .as_ref()
            .cloned()
            .ok_or_else(|| napi::Error::from_reason("E_STREAM_RESET"))?;
        let deadline = admission_deadline(self.budget.as_ref());
        let state = &self.write_error_slot;
        let target = WriteTarget {
            tx: &tx,
            budget: self.budget.as_ref(),
            finished: &self.finished,
            state,
        };
        let (done_tx, done_rx) = oneshot::channel::<std::result::Result<(), StreamFault>>();
        {
            // After the write in flight: it may have reset the half.
            let _gate = state.gate.hold_for_finish(target, deadline).await?;
            if state.abort.code().is_some() {
                return Err(ended_half_error(Some(state)));
            }
            enqueue_before(
                &tx,
                StreamCmd::FinishWithAck(done_tx),
                deadline,
                Some(state),
                self.budget.as_ref(),
            )
            .await?;
        }
        match done_rx.await {
            Ok(Ok(())) => Ok(()),
            Ok(Err(fault)) => Err(fault.into_napi()),
            // Queue drain can drop the reply after recording STOP_SENDING or closure.
            Err(_) => Err(ended_half_error(Some(state))),
        }
    }

    /// Release transport channels and bridge ownership immediately. N-API
    /// finalization may be delayed by the JS runtime, so stream wrappers call
    /// this during deterministic teardown instead of relying on GC.
    #[napi]
    pub fn dispose(&self) -> WtResult<()> {
        self.dispose_resources();
        self.release_live_counter();
        Ok(())
    }
}
