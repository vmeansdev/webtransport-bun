//! Single-chunk and batch read paths shared by the bidi and uni receive handles.

use super::*;
use crate::error::from_reason as wt_from_reason;
use crate::payload_buffer::PayloadBuffer;
use crate::read_ownership::ReadOwnershipState;
use crate::stream_fault::StreamFault;
use napi::Result;
use std::future::Future;
use std::sync::atomic::Ordering;

pub(super) trait ReadHandle: Sync {
    fn direct_ctx(&self) -> DirectReadCtx<'_>;
    fn bridge_ctx(&self) -> BridgeReadCtx<'_>;
    fn ensure_bridge(&self) -> impl Future<Output = Result<()>> + Send;
    fn read_hold(&self) -> &ReadHold;
}

/// A JavaScript read of the receive half: the previous read's reservation is
/// released as this one begins, and this one's is kept (see [`ReadHold`]). A
/// STOP_SENDING or release that raced the read releases what it kept.
async fn held_read<H: ReadHandle, T>(
    handle: &H,
    read: impl Future<Output = Result<T>>,
) -> Result<T> {
    handle.read_hold().release();
    let result = read.await;
    if handle.direct_ctx().read_aborted.load(Ordering::Acquire) {
        handle.read_hold().release();
    }
    result
}

pub(super) async fn read_deferred_direct<H: ReadHandle>(
    handle: &H,
) -> Result<Option<Option<PayloadBuffer>>> {
    read_deferred_direct_kept(handle, None).await
}

async fn read_deferred_direct_kept<H: ReadHandle>(
    handle: &H,
    hold: Option<&ReadHold>,
) -> Result<Option<Option<PayloadBuffer>>> {
    // A reset a batch already consumed is reported here too: mixing
    // `read()` and `readBatch()` on one stream must not lose it.
    if let Some(fault) = handle.direct_ctx().deferred_terminal.get() {
        return Err(fault.into_napi());
    }
    // Ownership gate: see `read_deferred_direct_batch` — only a
    // `Deferred` readable half may be read directly.
    if !handle.direct_ctx().ownership.begin_direct_read() {
        return Ok(None);
    }
    let pending = handle
        .direct_ctx()
        .deferred_recv
        .lock()
        .map_err(|_| napi::Error::from_reason("E_INTERNAL: deferred stream lock poisoned"))?
        .take();
    let Some((mut recv_stream, guard)) = pending else {
        handle.direct_ctx().ownership.direct_read_lost();
        return Ok(None);
    };
    // Armed before the flag is read; see `read_deferred_direct_batch`.
    let notified = handle.direct_ctx().read_abort.notified();
    tokio::pin!(notified);
    if handle.direct_ctx().read_aborted.load(Ordering::Acquire) {
        recv_stream.stop(handle.direct_ctx().stop_code.load(Ordering::Acquire));
        drop(guard);
        handle.direct_ctx().ownership.end_direct_read_consumed();
        return Err(wt_from_reason("E_STREAM_RESET"));
    }

    // read_chunk hands out the transport's refcounted bytes: no 4 KiB
    // stack scratch inflating the boxed future, no copy-out. One quinn
    // assembler chunk per call (the coalescing read() could merge several),
    // so chunk sizes JS observes may be smaller, never larger.
    let _probe_direct = await_probe::enter(&await_probe::DIRECT_QUINN_READ);
    let result = tokio::select! {
        value = recv_stream.quic_stream_mut().read_chunk(STREAM_READ_BUFFER_BYTES, true) => value,
        _ = &mut notified => {
            recv_stream.stop(handle.direct_ctx().stop_code.load(Ordering::Acquire));
            drop(guard);
            handle.direct_ctx().ownership.end_direct_read_consumed();
            return Err(wt_from_reason("E_STREAM_RESET"));
        }
    };
    let read_result = match result {
        Ok(value) => value,
        Err(error) => {
            drop(guard);
            handle.direct_ctx().ownership.end_direct_read_consumed();
            return Err(StreamFault::from_quic_read(&error).into_napi());
        }
    };
    let Some(chunk_bytes) = read_result.map(|chunk| chunk.bytes) else {
        drop(guard);
        handle.direct_ctx().ownership.end_direct_read_consumed();
        return Ok(Some(None));
    };
    let n = chunk_bytes.len();
    let budget = installed_budget(
        handle.direct_ctx().budget,
        handle.direct_ctx().deferred_budget,
    )?;
    if let Some(ref b) = budget {
        if should_reset_on_oversized_chunk(n as u64, &Some(b.clone())) {
            recv_stream.stop(0);
            drop(guard);
            handle.direct_ctx().ownership.end_direct_read_consumed();
            return Err(wt_from_reason("E_STREAM_RESET"));
        }
        let reserved = {
            let _probe = await_probe::enter(&await_probe::DIRECT_BUDGET_WAIT);
            tokio::select! {
                reserved = b.reserve_or_wait(n as u64) => reserved,
                // A wait dropped here has reserved nothing.
                _ = &mut notified => {
                    recv_stream.stop(handle.direct_ctx().stop_code.load(Ordering::Acquire));
                    drop(guard);
                    handle.direct_ctx().ownership.end_direct_read_consumed();
                    return Err(wt_from_reason("E_STREAM_RESET"));
                }
            }
        };
        if !reserved {
            recv_stream.stop(0);
            drop(guard);
            handle.direct_ctx().ownership.end_direct_read_consumed();
            return Err(wt_from_reason("E_BACKPRESSURE_TIMEOUT"));
        }
    }
    if handle.direct_ctx().read_aborted.load(Ordering::Acquire) {
        if let Some(ref b) = budget {
            b.release(n as u64);
        }
        recv_stream.stop(handle.direct_ctx().stop_code.load(Ordering::Acquire));
        drop(guard);
        handle.direct_ctx().ownership.end_direct_read_consumed();
        return Err(wt_from_reason("E_STREAM_RESET"));
    }
    let mut chunk = StreamChunk::new_shared(chunk_bytes, budget, n as u64);
    if let Some(hold) = hold {
        hold.keep(chunk.detach_reservation());
    }
    let value = chunk.take_bytes().into();
    handle
        .direct_ctx()
        .direct_bytes_consumed
        .fetch_add(n as u64, Ordering::Relaxed);
    let mut deferred = handle
        .direct_ctx()
        .deferred_recv
        .lock()
        .map_err(|_| napi::Error::from_reason("E_INTERNAL: deferred stream lock poisoned"))?;
    if handle.direct_ctx().read_aborted.load(Ordering::Acquire) {
        recv_stream.stop(handle.direct_ctx().stop_code.load(Ordering::Acquire));
        drop(guard);
        handle.direct_ctx().ownership.end_direct_read_consumed();
    } else {
        *deferred = Some((recv_stream, guard));
        handle.direct_ctx().ownership.end_direct_read_keep();
    }
    Ok(Some(Some(value)))
}

pub(super) async fn feed_read_group<R, RF, B, BF>(
    group_id: u32,
    key: u32,
    max_bytes: u32,
    read: R,
    read_batch: B,
) -> Option<String>
where
    R: Fn() -> RF,
    RF: Future<Output = Result<Option<PayloadBuffer>>>,
    B: Fn(u32) -> BF,
    BF: Future<Output = Result<Option<CoalescedChunks>>>,
{
    let Some(group) = crate::read_group::lookup_group(group_id) else {
        return Some("E_INVALID_ARGUMENT: unknown read group".to_string());
    };
    let (read, read_batch) = (&read, &read_batch);
    crate::read_group::run_feeder(group, key, || async move {
        use crate::read_group::FeedChunk;
        if max_bytes == 0 {
            Ok(read().await?.map(FeedChunk::Single))
        } else {
            Ok(read_batch(max_bytes).await?.map(FeedChunk::Batch))
        }
    })
    .await
}

pub(super) async fn read_batch<H: ReadHandle>(
    handle: &H,
    max_bytes: u32,
) -> Result<Option<CoalescedChunks>> {
    held_read(handle, async {
        let mut batch = read_batch_unheld(handle, max_bytes).await?;
        if let Some(batch) = batch.as_mut() {
            handle.read_hold().keep(batch.detach_reservations());
        }
        Ok(batch)
    })
    .await
}

async fn read_batch_unheld<H: ReadHandle>(
    handle: &H,
    max_bytes: u32,
) -> Result<Option<CoalescedChunks>> {
    let _probe_method = await_probe::enter(&await_probe::READ_METHOD);
    if let Some(result) = read_deferred_direct_batch(handle.direct_ctx(), max_bytes).await? {
        return Ok(result);
    }
    // A sink owns the readable half permanently; surface that as its
    // own code instead of the bridge path's E_STREAM_RESET. Raw
    // napi::Error, not wt_from_reason: sink codes are outside the WtCode
    // table and the read methods resolve the reason string verbatim.
    if handle.direct_ctx().ownership.state() == ReadOwnershipState::Sink {
        return Err(napi::Error::from_reason("E_SINK_ACTIVE"));
    }
    handle.ensure_bridge().await?;
    let direct = handle.direct_ctx();
    let installed = installed_budget(direct.budget, direct.deferred_budget)?;
    read_bridge_batch(
        handle.bridge_ctx(),
        resolve_batch_budget(max_bytes, installed.as_ref()),
    )
    .await
}

pub(super) async fn read_single<H: ReadHandle>(handle: &H) -> Result<Option<PayloadBuffer>> {
    held_read(handle, read_single_kept(handle)).await
}

async fn read_single_kept<H: ReadHandle>(handle: &H) -> Result<Option<PayloadBuffer>> {
    let _probe_method = await_probe::enter(&await_probe::READ_METHOD);
    if let Some(result) = read_deferred_direct_kept(handle, Some(handle.read_hold())).await? {
        return Ok(result);
    }
    // A sink owns the readable half permanently; surface that as its
    // own code instead of the bridge path's E_STREAM_RESET. Raw
    // napi::Error, not wt_from_reason: sink codes are outside the WtCode
    // table and the read methods resolve the reason string verbatim.
    if handle.direct_ctx().ownership.state() == ReadOwnershipState::Sink {
        return Err(napi::Error::from_reason("E_SINK_ACTIVE"));
    }
    handle.ensure_bridge().await?;
    let read_rx = handle
        .bridge_ctx()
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
    let read_abort = handle.bridge_ctx().read_abort.notified();
    tokio::pin!(read_abort);
    if handle.bridge_ctx().read_aborted.load(Ordering::Acquire) {
        return Err(wt_from_reason("E_STREAM_RESET"));
    }
    let _probe_recv = await_probe::enter(&await_probe::RX_RECV);
    let result = match tokio::select! {
        value = rx.recv() => value,
        _ = &mut read_abort => {
            return Err(wt_from_reason("E_STREAM_RESET"));
        }
    } {
        // The reservation moves to the read hold; `take()` moves the payload.
        Some(mut chunk) => {
            handle.read_hold().keep(chunk.detach_reservation());
            Some(chunk.take().into())
        }
        None => {
            let bridge = handle.bridge_ctx();
            let deferred_slot = bridge
                .deferred_read_error_slot
                .lock()
                .ok()
                .and_then(|guard| guard.clone());
            if let Some(slot) = bridge.read_error_slot.or(deferred_slot.as_ref()) {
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
