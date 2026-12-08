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
    write_error_slot: Option<WriteErrorSlot>,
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
    pub(crate) fn new(write_tx: mpsc::Sender<StreamCmd>) -> Self {
        LIVE_UNI_SEND_HANDLES.fetch_add(1, Ordering::Relaxed);
        Self {
            write_tx: Mutex::new(Some(write_tx)),
            budget: None,
            write_error_slot: None,
            finished: AtomicBool::new(false),
            delivered: AtomicBool::new(true),
            released: AtomicBool::new(false),
            slot_watch: std::sync::OnceLock::new(),
        }
    }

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
            write_error_slot,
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

    fn dispose_resources(&self) {
        self.finished.store(true, Ordering::Release);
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

    pub(super) async fn write_bytes(&self, bytes: Vec<u8>) -> Result<()> {
        if self.finished.load(Ordering::Acquire) {
            return Err(napi::Error::from_reason("E_STREAM_RESET"));
        }
        if let Some(fault) = self.write_error_slot.as_ref().and_then(|s| s.fault()) {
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
        for bytes in write_pieces(bytes, self.budget.as_ref()) {
            let sz = bytes.len() as u64;
            // See the bidi write: one deadline per piece for reserve + enqueue.
            let deadline = admission_deadline(self.budget.as_ref());
            if let (Some(b), Some(deadline)) = (self.budget.as_ref(), deadline) {
                // Reliable-stream backpressure: park until budget frees (lossless)
                // instead of erroring, bounded by the backpressure timeout.
                if !b.reserve_or_wait_until(sz, deadline).await {
                    return Err(napi::Error::from_reason("E_BACKPRESSURE_TIMEOUT"));
                }
            }
            // Build the chunk immediately after reserving so it owns the reservation:
            // the finish re-check (and a send failure) below then drop it and release
            // the bytes. Building it after the re-check would leak the reservation.
            let chunk = StreamChunk::new(bytes, self.budget.clone(), sz);
            if self.finished.load(Ordering::Acquire) {
                return Err(napi::Error::from_reason("E_STREAM_RESET"));
            }
            // On timeout or send failure the chunk drops here, releasing its
            // reservation, and nothing of it is ever written.
            enqueue_before(&tx, StreamCmd::Data(chunk), deadline).await?;
        }
        Ok(())
    }

    #[napi]
    pub fn reset(&self, code: u32) -> WtResult<()> {
        self.finished.store(true, Ordering::Release);
        // Out of band: the bridge may be parked in write_all with a full queue.
        if let Some(state) = self.write_error_slot.as_ref() {
            state.abort.fire(code);
        }
        Ok(())
    }

    #[napi]
    pub fn finish(&self) -> WtResult<()> {
        self.finished.store(true, Ordering::Release);
        let tx = self
            .write_tx
            .lock()
            .ok()
            .and_then(|guard| guard.as_ref().cloned());
        send_ctrl_lossless(&tx, StreamCmd::Finish);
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
        self.finished.store(true, Ordering::Release);
        let tx = self
            .write_tx
            .lock()
            .map_err(|_| napi::Error::from_reason("E_INTERNAL: stream write lock poisoned"))?
            .as_ref()
            .cloned()
            .ok_or_else(|| napi::Error::from_reason("E_STREAM_RESET"))?;
        let deadline = admission_deadline(self.budget.as_ref());
        let (done_tx, done_rx) = oneshot::channel::<std::result::Result<(), StreamFault>>();
        enqueue_before(&tx, StreamCmd::FinishWithAck(done_tx), deadline).await?;
        match done_rx.await {
            Ok(Ok(())) => Ok(()),
            Ok(Err(fault)) => Err(fault.into_napi()),
            Err(_) => Err(napi::Error::from_reason("E_STREAM_RESET")),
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
