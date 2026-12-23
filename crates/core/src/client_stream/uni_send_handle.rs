//! A unidirectional send stream: its owner, write backpressure, finish, and reset.

use super::*;
use crate::error::{WtError, WtResult};
use crate::stream_fault::StreamFault;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use tokio::sync::{mpsc, oneshot};

/// A uni send stream's state, shared by its owner and every write or
/// finish it started; see [`super::bidi_handle::BidiStreamCore`].
pub struct UniSendCore {
    write_tx: Mutex<Option<mpsc::Sender<StreamCmd>>>,
    budget: Option<StreamBudget>,
    write_error_slot: WriteErrorSlot,
    /// See `BidiStream::finished`.
    finished: AtomicBool,
    /// False only for a server-created stream the create call has not yet
    /// handed to JS; see `BidiStream::pending_delivery`.
    delivered: AtomicBool,
    released: AtomicBool,
    /// Reaches the slot guard after it moved into a bridge task, so a
    /// finalised handle can still mark the stream abandoned.
    slot_watch: std::sync::OnceLock<Arc<AtomicBool>>,
    session_over: SessionOver,
}

/// Owns one outgoing uni stream; see [`BidiStream`].
pub struct UniSendStream {
    core: Arc<UniSendCore>,
}

impl std::ops::Deref for UniSendStream {
    type Target = UniSendCore;

    fn deref(&self) -> &UniSendCore {
        &self.core
    }
}

impl UniSendStream {
    /// The state a call's future owns, so it outlives this owner.
    pub fn core(&self) -> Arc<UniSendCore> {
        Arc::clone(&self.core)
    }

    #[cfg(test)]
    pub(crate) fn new_with_budget(
        write_tx: mpsc::Sender<StreamCmd>,
        budget: Option<StreamBudget>,
    ) -> Self {
        let state = WriteState::new(BridgeRuntime::server_for_tests(0));
        Self::new_with_budget_and_slot(write_tx, budget, state)
    }

    pub(crate) fn new_with_budget_and_slot(
        write_tx: mpsc::Sender<StreamCmd>,
        budget: Option<StreamBudget>,
        write_error_slot: WriteErrorSlot,
    ) -> Self {
        LIVE_UNI_SEND_HANDLES.fetch_add(1, Ordering::Relaxed);
        let budget = budget.map(|b| b.for_send());
        let session = budget.as_ref().map(|budget| &budget.session_metrics);
        let core = UniSendCore {
            session_over: SessionOver::of(session),
            write_tx: Mutex::new(Some(write_tx)),
            budget,
            write_error_slot,
            finished: AtomicBool::new(false),
            delivered: AtomicBool::new(true),
            released: AtomicBool::new(false),
            slot_watch: std::sync::OnceLock::new(),
        };
        Self {
            core: Arc::new(core),
        }
    }

    /// See [`BidiStream::dispose`].
    pub fn dispose(&self) {
        let over = self.session_is_over();
        SessionOver::note_cut_off(over, &self.finished, &self.write_error_slot);
        let core = self.core();
        let release = move || core.dispose_now();
        self.session_over
            .release_when_silent(over, self.write_error_slot.runtime(), release);
    }

    /// Lets the finaliser mark the slot guard, which the write bridge owns.
    /// The stream starts undelivered: the create call marks it when it hands
    /// the handle to JS, so one dropped before that is not counted.
    pub fn watching_slot(self, watch: Arc<AtomicBool>) -> Self {
        let _ = self.slot_watch.set(watch);
        self.delivered.store(false, Ordering::Release);
        self
    }
}

impl UniSendCore {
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

    /// RESET_STREAM with `code`; nothing once the session is over.
    pub fn reset(&self, code: u32) {
        if self.session_is_over() {
            return;
        }
        self.finished.store(true, Ordering::Release);
        // Out of band: the bridge may be parked in write_all with a full queue.
        self.write_error_slot.abort(code);
    }

    /// Queue the FIN; [`Self::finish_wait_inner`] also waits for its ack.
    pub fn finish(&self) {
        self.end_half();
        let tx = self
            .write_tx
            .lock()
            .ok()
            .and_then(|guard| guard.as_ref().cloned());
        // A write in flight queues the FIN as it ends, or resets the half if
        // it leaves part of itself queued.
        let state = &self.write_error_slot;
        if state.gate.finish(&state.abort)
            && let Some(tx) = tx
        {
            state.send_finish(&tx);
        }
    }

    fn dispose_now(&self) {
        self.dispose_resources();
        self.release_live_counter();
    }

    fn session_is_over(&self) -> bool {
        self.session_over.is_over(Some(&self.write_error_slot))
    }
}

impl Drop for UniSendStream {
    fn drop(&mut self) {
        // Never finished, reset or disposed: the write bridge holds the slot
        // until this finaliser closes its channel.
        if self.delivered.load(Ordering::Acquire)
            && !self.finished.load(Ordering::Acquire)
            && !self.released.load(Ordering::Acquire)
            && !self.session_over.is_releasing()
            && let Some(watch) = self.slot_watch.get()
        {
            watch.store(true, Ordering::Release);
        }
        if self.session_is_over() {
            return self.dispose();
        }
        self.release_live_counter();
    }
}

impl UniSendCore {
    pub async fn write_bytes(&self, bytes: Vec<u8>) -> WtResult<()> {
        if self.finished.load(Ordering::Acquire) {
            return Err(ended_half_error(Some(&self.write_error_slot)));
        }
        if let Some(fault) = self.write_error_slot.fault() {
            return Err(fault.into_error());
        }
        let tx = self
            .write_tx
            .lock()
            .map_err(|_| WtError::exact("E_INTERNAL: stream write lock poisoned"))?
            .as_ref()
            .cloned()
            .ok_or_else(|| ended_half_error(Some(&self.write_error_slot)))?;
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

    pub async fn finish_wait_inner(&self) -> WtResult<()> {
        let _probe_method = await_probe::enter(&await_probe::FINISH_METHOD);
        self.end_half();
        let tx = self
            .write_tx
            .lock()
            .map_err(|_| WtError::exact("E_INTERNAL: stream write lock poisoned"))?
            .as_ref()
            .cloned()
            .ok_or_else(|| ended_half_error(Some(&self.write_error_slot)))?;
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
        match crate::queued_reply::queued_reply(&tx, done_rx).await {
            Some(Ok(())) => Ok(()),
            Some(Err(fault)) => Err(fault.into_error()),
            // Queue drain can drop the reply after recording STOP_SENDING or closure.
            None => Err(ended_half_error(Some(state))),
        }
    }
}
