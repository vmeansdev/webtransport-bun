//! ClientBidiStreamHandle write, lazy write-bridge spawn, reset, and finish paths.

use super::*;
use crate::error::from_reason as wt_from_reason;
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
        let send_stream = self
            .lazy_send_stream
            .lock()
            .map_err(|_| napi::Error::from_reason("E_INTERNAL: lazy stream lock poisoned"))?
            .take()
            .ok_or_else(|| napi::Error::from_reason("E_STREAM_RESET"))?;
        let write_error_slot = {
            let mut slot = self
                .write_error_slot
                .lock()
                .map_err(|_| napi::Error::from_reason("E_INTERNAL: write error lock poisoned"))?;
            if let Some(existing) = slot.as_ref() {
                existing.clone()
            } else {
                let created = WriteState::new();
                *slot = Some(created.clone());
                created
            }
        };
        let (write_tx, write_rx) = mpsc::channel::<StreamCmd>(STREAM_CHANNEL_CAPACITY);
        spawn_bidi_write_bridge_on(
            self.bridge_runtime.get(),
            send_stream,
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
    }

    pub(crate) async fn write_inner(&self, chunk: napi::bindgen_prelude::Buffer) -> Result<()> {
        self.write_bytes(chunk.to_vec()).await
    }

    pub(super) async fn write_bytes(&self, bytes: Vec<u8>) -> Result<()> {
        let _probe_method = await_probe::enter(&await_probe::WRITE_METHOD);
        // A finished/reset stream never accepts more data: reject deterministically
        // rather than letting a late write race into the channel behind the FIN.
        if self.finished.load(Ordering::Acquire) {
            return Err(wt_from_reason("E_STREAM_RESET"));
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
        for bytes in write_pieces(bytes, budget.as_ref()) {
            let sz = bytes.len() as u64;
            // One deadline per piece covers both the byte reservation and the
            // command enqueue: a stalled peer fails the write at the configured
            // backpressure timeout, while a slow but draining one keeps a large
            // write moving piece by piece.
            let deadline = admission_deadline(budget.as_ref());
            if let (Some(b), Some(deadline)) = (budget.as_ref(), deadline) {
                // Reliable-stream backpressure: park until budget frees (lossless)
                // instead of erroring, bounded by the backpressure timeout.
                if !b.reserve_or_wait_until(sz, deadline).await {
                    return Err(wt_from_reason("E_BACKPRESSURE_TIMEOUT"));
                }
            }
            // Build the chunk NOW, immediately after reserving, so it owns the
            // reservation: every early return below (the finish re-check, a send
            // failure) drops it and releases the global/session/stream bytes.
            // Building it *after* the re-check would strand the bytes reserved by
            // reserve_or_wait when the re-check returns early — a budget leak.
            let chunk = StreamChunk::new(bytes, budget.clone(), sz);
            // Re-check after the (awaited) reservation: finish/reset issued during
            // the park must still win — `chunk` is dropped here (releasing its
            // bytes) instead of being written after the FIN.
            //
            // Deterministic under the single-runtime execution model: finish()/reset()
            // set `finished` synchronously *before* enqueuing their control command,
            // so a write issued after them is rejected above, and a write concurrent
            // with them (its future parked here) is rejected by this re-check. If the
            // send below parks on a full channel, tokio wakes waiters FIFO, so this
            // Data (registered first) is enqueued ahead of a later FIN — no reorder.
            // (WHATWG serializes write/close through the facade; this covers the raw
            // handle.)
            if self.finished.load(Ordering::Acquire) {
                return Err(wt_from_reason("E_STREAM_RESET"));
            }
            // On timeout or send failure the chunk drops here, releasing its
            // reservation, and nothing of it is ever written.
            enqueue_before(&tx, StreamCmd::Data(chunk), deadline).await?;
        }
        Ok(())
    }

    pub(super) fn reset_inner(&self, code: u32) -> WtResult<()> {
        self.finished.store(true, Ordering::Release);
        // Reset must terminate the receive bridge too. The JS facade normally
        // sends STOP_SENDING first, but native callers and delayed wrapper
        // teardown must not leave a recv task holding the transport stream.
        let _ = self.stop_sending(code);
        // Accepted server bidi streams keep their send half lazy until JS writes.
        // Resetting such a stream must not materialize a write bridge just to send
        // one terminal control frame: that bridge can outlive the JS wrapper during
        // session teardown and retain the native handle. Reset the transport-owned
        // send stream directly while it is still lazy.
        if let Ok(mut lazy) = self.lazy_send_stream.lock() {
            if let Some(mut send_stream) = lazy.take() {
                let _ = send_stream.reset(code);
                return Ok(());
            }
        }
        // Out of band: the bridge may be parked in write_all with a full queue.
        if self.ensure_write_tx().is_ok() {
            if let Some(state) = self.write_state() {
                state.abort.fire(code);
            }
        }
        Ok(())
    }

    pub(super) fn finish_inner(&self) -> WtResult<()> {
        self.finished.store(true, Ordering::Release);
        if let Ok(tx) = self.ensure_write_tx() {
            send_ctrl_lossless(&Some(tx), StreamCmd::Finish);
        }
        Ok(())
    }

    pub(crate) async fn finish_wait_inner(&self) -> Result<()> {
        let _probe_method = await_probe::enter(&await_probe::FINISH_METHOD);
        self.finished.store(true, Ordering::Release);
        let tx = self.ensure_write_tx()?;
        let deadline = admission_deadline(self.send_budget_for_deadline().as_ref());
        let (done_tx, done_rx) = oneshot::channel::<std::result::Result<(), StreamFault>>();
        enqueue_before(&tx, StreamCmd::FinishWithAck(done_tx), deadline).await?;
        match done_rx.await {
            Ok(Ok(())) => Ok(()),
            Ok(Err(fault)) => Err(fault.into_napi()),
            Err(_) => Err(napi::Error::from_reason("E_STREAM_RESET")),
        }
    }
}
