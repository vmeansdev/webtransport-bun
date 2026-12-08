//! ClientUniRecvHandle direct, bridged, batch, read-group, sink, and stop_sending paths.

use super::*;
use crate::error::from_reason as wt_from_reason;
use crate::read_ownership::ReadOwnershipState;
use crate::stream_fault::StreamFault;
use napi::Result;
use std::sync::atomic::Ordering;
use std::sync::Arc;

impl ClientUniRecvHandle {
    pub(super) async fn read_deferred_direct(
        &self,
    ) -> Result<Option<Option<crate::payload_buffer::PayloadBuffer>>> {
        // A reset a batch already consumed is reported here too: mixing
        // `read()` and `readBatch()` on one stream must not lose it.
        if let Some(fault) = self.deferred_terminal.get() {
            return Err(fault.into_napi());
        }
        // Ownership gate: see `read_deferred_direct_batch` — only a
        // `Deferred` readable half may be read directly.
        if !self.read_ownership.begin_direct_read() {
            return Ok(None);
        }
        let pending = self
            .deferred_recv
            .lock()
            .map_err(|_| napi::Error::from_reason("E_INTERNAL: deferred stream lock poisoned"))?
            .take();
        let Some((mut recv_stream, guard)) = pending else {
            self.read_ownership.direct_read_lost();
            return Ok(None);
        };
        if self.read_aborted.load(Ordering::Acquire) {
            recv_stream.stop(0);
            drop(guard);
            self.read_ownership.end_direct_read_consumed();
            return Err(wt_from_reason("E_STREAM_RESET"));
        }

        let notified = self.read_abort.notified();
        tokio::pin!(notified);
        // read_chunk hands out the transport's refcounted bytes: no 4 KiB
        // stack scratch inflating the boxed future, no copy-out. One quinn
        // assembler chunk per call (the coalescing read() could merge several),
        // so chunk sizes JS observes may be smaller, never larger.
        let _probe_direct = await_probe::enter(&await_probe::DIRECT_QUINN_READ);
        let result = tokio::select! {
            value = recv_stream.quic_stream_mut().read_chunk(STREAM_READ_BUFFER_BYTES, true) => value,
            _ = &mut notified => {
                recv_stream.stop(0);
                drop(guard);
                self.read_ownership.end_direct_read_consumed();
                return Err(wt_from_reason("E_STREAM_RESET"));
            }
        };
        let read_result = match result {
            Ok(value) => value,
            Err(error) => {
                drop(guard);
                self.read_ownership.end_direct_read_consumed();
                return Err(StreamFault::from_quic_read(&error).into_napi());
            }
        };
        let Some(chunk_bytes) = read_result.map(|chunk| chunk.bytes) else {
            drop(guard);
            self.read_ownership.end_direct_read_consumed();
            return Ok(Some(None));
        };
        let n = chunk_bytes.len();
        let budget = installed_budget(&self.budget, &self.deferred_budget)?;
        if let Some(ref b) = budget {
            if should_reset_on_oversized_chunk(n as u64, &Some(b.clone())) {
                recv_stream.stop(0);
                drop(guard);
                self.read_ownership.end_direct_read_consumed();
                return Err(wt_from_reason("E_STREAM_RESET"));
            }
            if !{
                let _probe = await_probe::enter(&await_probe::DIRECT_BUDGET_WAIT);
                b.reserve_or_wait(n as u64).await
            } {
                recv_stream.stop(0);
                drop(guard);
                self.read_ownership.end_direct_read_consumed();
                return Err(wt_from_reason("E_BACKPRESSURE_TIMEOUT"));
            }
        }
        if self.read_aborted.load(Ordering::Acquire) {
            if let Some(ref b) = budget {
                b.release(n as u64);
            }
            recv_stream.stop(0);
            drop(guard);
            self.read_ownership.end_direct_read_consumed();
            return Err(wt_from_reason("E_STREAM_RESET"));
        }
        let chunk = StreamChunk::new_shared(chunk_bytes, budget, n as u64);
        let value = chunk.take_bytes().into();
        self.direct_bytes_consumed
            .fetch_add(n as u64, Ordering::Relaxed);
        let mut deferred = self
            .deferred_recv
            .lock()
            .map_err(|_| napi::Error::from_reason("E_INTERNAL: deferred stream lock poisoned"))?;
        if self.read_aborted.load(Ordering::Acquire) {
            recv_stream.stop(0);
            drop(guard);
            self.read_ownership.end_direct_read_consumed();
        } else {
            *deferred = Some((recv_stream, guard));
            self.read_ownership.end_direct_read_keep();
        }
        Ok(Some(Some(value)))
    }

    pub(super) async fn feed_read_group_inner(
        &self,
        group_id: u32,
        key: u32,
        max_bytes: u32,
    ) -> Option<String> {
        let Some(group) = crate::read_group::lookup_group(group_id) else {
            return Some("E_INVALID_ARGUMENT: unknown read group".to_string());
        };
        crate::read_group::run_feeder(group, key, || async move {
            use crate::read_group::FeedChunk;
            if max_bytes == 0 {
                Ok(self.read_inner().await?.map(FeedChunk::Single))
            } else {
                Ok(self
                    .read_batch_inner(max_bytes)
                    .await?
                    .map(FeedChunk::Batch))
            }
        })
        .await
    }

    pub(super) async fn read_batch_inner(&self, max_bytes: u32) -> Result<Option<CoalescedChunks>> {
        let _probe_method = await_probe::enter(&await_probe::READ_METHOD);
        if let Some(result) = read_deferred_direct_batch(
            DirectReadCtx {
                ownership: &self.read_ownership,
                deferred_recv: &self.deferred_recv,
                budget: &self.budget,
                deferred_budget: &self.deferred_budget,
                read_abort: &self.read_abort,
                read_aborted: &self.read_aborted,
                deferred_terminal: &self.deferred_terminal,
                direct_bytes_consumed: &self.direct_bytes_consumed,
            },
            max_bytes,
        )
        .await?
        {
            return Ok(result);
        }
        // A sink owns the readable half permanently; surface that as its
        // own code instead of the bridge path's E_STREAM_RESET. Raw
        // napi::Error, not wt_from_reason: sink codes are outside the WtCode
        // table and the read methods resolve the reason string verbatim.
        if self.read_ownership.state() == ReadOwnershipState::Sink {
            return Err(napi::Error::from_reason("E_SINK_ACTIVE"));
        }
        self.ensure_deferred_read_bridge().await?;
        let installed = installed_budget(&self.budget, &self.deferred_budget)?;
        read_bridge_batch(
            BridgeReadCtx {
                read_rx: &self.read_rx,
                read_error_slot: self.read_error_slot.as_ref(),
                deferred_read_error_slot: &self.deferred_read_error_slot,
                read_abort: &self.read_abort,
                read_aborted: &self.read_aborted,
            },
            resolve_batch_budget(max_bytes, installed.as_ref()),
        )
        .await
    }

    pub(crate) async fn read_inner(&self) -> Result<Option<crate::payload_buffer::PayloadBuffer>> {
        let _probe_method = await_probe::enter(&await_probe::READ_METHOD);
        if let Some(result) = self.read_deferred_direct().await? {
            return Ok(result);
        }
        // A sink owns the readable half permanently; surface that as its
        // own code instead of the bridge path's E_STREAM_RESET. Raw
        // napi::Error, not wt_from_reason: sink codes are outside the WtCode
        // table and the read methods resolve the reason string verbatim.
        if self.read_ownership.state() == ReadOwnershipState::Sink {
            return Err(napi::Error::from_reason("E_SINK_ACTIVE"));
        }
        self.ensure_deferred_read_bridge().await?;
        let read_rx = self
            .read_rx
            .lock()
            .map_err(|_| napi::Error::from_reason("E_INTERNAL: stream read lock poisoned"))?
            .as_ref()
            .cloned()
            .ok_or_else(|| wt_from_reason("E_STREAM_RESET"))?;
        let mut rx = {
            let _probe = await_probe::enter(&await_probe::RX_MUTEX);
            read_rx.lock().await
        };
        let read_abort = self.read_abort.notified();
        tokio::pin!(read_abort);
        if self.read_aborted.load(Ordering::Acquire) {
            return Err(wt_from_reason("E_STREAM_RESET"));
        }
        let _probe_recv = await_probe::enter(&await_probe::RX_RECV);
        let result = match tokio::select! {
            value = rx.recv() => value,
            _ = &mut read_abort => {
                return Err(wt_from_reason("E_STREAM_RESET"));
            }
        } {
            // `chunk.take()` moves the payload out; the reservation is released
            // when the chunk drops at the end of this scope (see StreamChunk).
            Some(chunk) => Some(chunk.take().into()),
            None => {
                let deferred_slot = self
                    .deferred_read_error_slot
                    .lock()
                    .ok()
                    .and_then(|guard| guard.clone());
                if let Some(slot) = self.read_error_slot.as_ref().or(deferred_slot.as_ref()) {
                    if let Ok(guard) = slot.lock() {
                        if let Some(fault) = *guard {
                            return Err(fault.into_napi());
                        }
                    }
                }
                None
            }
        };
        Ok(result)
    }
}
