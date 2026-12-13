//! ClientBidiStreamHandle write, lazy write-bridge spawn, reset, and finish paths.

use super::*;
use crate::error::WtResult;
use crate::stream_fault::StreamFault;
use napi::Result;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use tokio::sync::{mpsc, oneshot};

impl ClientBidiStreamHandle {
    pub(super) fn write_state(&self) -> Option<WriteErrorSlot> {
        self.write_error_slot.lock().ok()?.clone()
    }

    /// The budget whose backpressure timeout bounds a control command's enqueue.
    /// The half is over: a write waiting for send room settles now. Call it
    /// after setting `finished`.
    pub(super) fn wake_waiting_writes(&self) {
        if let Some(state) = self.write_state() {
            state.ended.notify_waiters();
        }
    }

    pub(super) fn send_budget_for_deadline(&self) -> Option<StreamBudget> {
        let send = self.send_budget.lock().ok()?.clone();
        send.or_else(|| self.budget.lock().ok()?.clone())
    }

    pub(super) fn ensure_write_tx(&self) -> Result<mpsc::Sender<StreamCmd>> {
        let mut tx_guard = self
            .write_tx
            .lock()
            .map_err(|_| napi::Error::from_reason("E_INTERNAL: stream write lock poisoned"))?;
        if let Some(tx) = tx_guard.as_ref() {
            return Ok(tx.clone());
        }
        let taken = self
            .lazy_send_stream
            .lock()
            .map_err(|_| napi::Error::from_reason("E_INTERNAL: lazy stream lock poisoned"))?
            .take();
        let Some(send_stream) = taken else {
            // The idle watcher may have ended the half on the peer's
            // STOP_SENDING; it records why before it takes the stream.
            return Err(match self.write_state().and_then(|state| state.fault()) {
                Some(fault) => fault.into_napi(),
                None => napi::Error::from_reason("E_STREAM_RESET"),
            });
        };
        self.end_idle_send_watch();
        let write_error_slot = self.write_state_or_init()?;
        let (write_tx, write_rx) = mpsc::channel::<StreamCmd>(STREAM_CHANNEL_CAPACITY);
        spawn_bidi_write_bridge_on(
            self.bridge_runtime.get(),
            send_stream,
            Arc::clone(&self.send_slot),
            write_rx,
            write_error_slot,
        );
        *tx_guard = Some(write_tx.clone());
        Ok(write_tx)
    }

    /// Handle one ordered load/evidence bidi probe without crossing the N-API
    /// stream-wrapper boundary. The public stream methods remain unchanged;
    /// this helper is only used by the internal native probe harness.
    pub(crate) async fn handle_native_probe(&self) -> Result<()> {
        let result = async {
            let payload = self.read_deferred_direct().await?.flatten();
            let Some(payload) = payload else {
                self.reset(0)?;
                return Ok(());
            };
            if payload.as_ref().starts_with(b"probe:bidi-reset:") {
                self.reset(42)?;
            } else if payload.as_ref().starts_with(b"probe:bidi-echo:") {
                self.write_bytes(payload.into_vec()).await?;
                self.finish_wait_inner().await?;
            } else {
                self.reset(0)?;
            }
            Ok(())
        }
        .await;
        let _ = self.dispose();
        result
    }

    pub(super) fn abort_read(&self) {
        self.read_aborted.store(true, Ordering::Release);
        self.read_abort.notify_waiters();
        self.read_hold.release();
    }

    pub(crate) async fn write_inner(&self, chunk: napi::bindgen_prelude::Buffer) -> Result<()> {
        self.write_bytes(chunk.to_vec()).await
    }

    pub(super) async fn write_bytes(&self, bytes: Vec<u8>) -> Result<()> {
        let _probe_method = await_probe::enter(&await_probe::WRITE_METHOD);
        // A finished/reset stream never accepts more data: reject deterministically
        // rather than letting a late write race into the channel behind the FIN.
        if self.finished.load(Ordering::Acquire) {
            return Err(ended_half_error(self.write_state().as_deref()));
        }
        if let Ok(slot) = self.write_error_slot.lock() {
            if let Some(fault) = slot.as_ref().and_then(|state| state.fault()) {
                return Err(fault.into_napi());
            }
        }
        if bytes.is_empty() {
            return Ok(());
        }
        let tx = self.ensure_write_tx()?;
        // An accepted stream that is only ever written keeps its budget deferred
        // until here: materialize it on this side too, otherwise a push-style
        // server bypasses the queue limits entirely.
        let budget = {
            let recv = installed_budget(&self.budget, &self.deferred_budget)?;
            let mut guard = self
                .send_budget
                .lock()
                .map_err(|_| napi::Error::from_reason("E_INTERNAL: send budget lock poisoned"))?;
            if guard.is_none() {
                *guard = recv.as_ref().map(StreamBudget::for_send);
            }
            guard.clone()
        };
        let state = self.write_state_or_init()?;
        let target = WriteTarget {
            tx: &tx,
            budget: budget.as_ref(),
            finished: &self.finished,
            state: &state,
        };
        admit_write(target, bytes).await
    }

    pub(super) fn reset_inner(&self, code: u32) -> WtResult<()> {
        self.finished.store(true, Ordering::Release);
        // Accepted server bidi streams keep their send half lazy until JS writes.
        // Resetting such a stream must not materialize a write bridge just to send
        // one terminal control frame: that bridge can outlive the JS wrapper during
        // session teardown and retain the native handle. Reset the transport-owned
        // send stream directly while it is still lazy; its slot share goes with it.
        // No write can be waiting on a lazy half (a write starts its bridge),
        // so nothing here needs waking.
        if let Ok(mut lazy) = self.lazy_send_stream.lock() {
            if let Some(mut send_stream) = lazy.take() {
                drop(lazy);
                self.end_idle_send_watch();
                let _ = send_stream.reset(code);
                release_send_slot(&self.send_slot);
                return Ok(());
            }
        }
        // Out of band: the bridge may be parked in write_all with a full queue.
        if self.ensure_write_tx().is_ok() {
            if let Some(state) = self.write_state() {
                state.abort(code);
            }
        }
        Ok(())
    }

    pub(super) fn finish_inner(&self) -> WtResult<()> {
        self.finished.store(true, Ordering::Release);
        self.wake_waiting_writes();
        if let Ok(tx) = self.ensure_write_tx() {
            // A write in flight queues the FIN as it ends, or resets the half
            // if it leaves part of itself queued.
            if let Ok(state) = self.write_state_or_init() {
                if state.gate.finish(&state.abort) {
                    state.send_finish(&tx);
                }
            }
        }
        Ok(())
    }

    pub(crate) async fn finish_wait_inner(&self) -> Result<()> {
        let _probe_method = await_probe::enter(&await_probe::FINISH_METHOD);
        self.finished.store(true, Ordering::Release);
        self.wake_waiting_writes();
        let tx = self.ensure_write_tx()?;
        let state = self.write_state_or_init()?;
        let budget = self.send_budget_for_deadline();
        let deadline = admission_deadline(budget.as_ref());
        let target = WriteTarget {
            tx: &tx,
            budget: budget.as_ref(),
            finished: &self.finished,
            state: &state,
        };
        let (done_tx, done_rx) = oneshot::channel::<std::result::Result<(), StreamFault>>();
        {
            // After the write in flight: it may have reset the half.
            let _gate = state.gate.hold_for_finish(target, deadline).await?;
            if state.abort.code().is_some() {
                return Err(ended_half_error(Some(&state)));
            }
            enqueue_before(
                &tx,
                StreamCmd::FinishWithAck(done_tx),
                deadline,
                Some(&state),
                budget.as_ref(),
            )
            .await?;
        }
        match done_rx.await {
            Ok(Ok(())) => Ok(()),
            Ok(Err(fault)) => Err(fault.into_napi()),
            // Queue drain can drop the reply after recording STOP_SENDING or closure.
            Err(_) => Err(ended_half_error(Some(&state))),
        }
    }
}
