//! Deferred-direct batch read path directly on a QUIC RecvStream.

use super::*;
use crate::error::from_reason as wt_from_reason;
use crate::stream_fault::StreamFault;
use napi::Result;
use std::sync::atomic::Ordering;

pub(super) async fn read_deferred_direct_batch(
    ctx: DirectReadCtx<'_>,
    requested_bytes: u32,
) -> Result<Option<Option<CoalescedChunks>>> {
    // A terminal event an earlier batch consumed is reported here, before the
    // stream is touched: quinn cannot re-report a reset, so this latch is the
    // only remaining record of it.
    if let Some(fault) = ctx.deferred_terminal.get() {
        return Err(fault.into_napi());
    }
    // The ownership gate replaces "was the deferred slot occupied" as the
    // direct-read admission check: only a `Deferred` readable half may be
    // read directly, and claiming it is atomic, so a concurrent sink open or
    // second reader observes `DirectReadActive` instead of an ambiguous
    // empty slot.
    if !ctx.ownership.begin_direct_read() {
        return Ok(None);
    }
    let pending = ctx
        .deferred_recv
        .lock()
        .map_err(|_| napi::Error::from_reason("E_INTERNAL: deferred stream lock poisoned"))?
        .take();
    let Some((mut recv_stream, guard)) = pending else {
        // Teardown emptied the slot between the claim and the take.
        ctx.ownership.direct_read_lost();
        return Ok(None);
    };
    // Armed before the flag is read: a stop that lands after the check has
    // already called notify_waiters(), which only a Notified that exists by
    // then sees. Armed after, the read would wait on the peer with the stream
    // in hand and the stop would never reach the wire.
    let notified = ctx.read_abort.notified();
    tokio::pin!(notified);
    if ctx.read_aborted.load(Ordering::Acquire) {
        recv_stream.stop(ctx.stop_code.load(Ordering::Acquire));
        drop(guard);
        ctx.ownership.end_direct_read_consumed();
        return Err(wt_from_reason("E_STREAM_RESET"));
    }

    let budget = installed_budget(ctx.budget, ctx.deferred_budget)?;
    let max_bytes = resolve_batch_budget(requested_bytes, budget.as_ref());

    let _probe_direct = await_probe::enter(&await_probe::DIRECT_QUINN_READ);
    let first_len = max_bytes.min(STREAM_READ_BUFFER_BYTES);
    let result = tokio::select! {
        value = recv_stream.quic_stream_mut().read_chunk(first_len, true) => value,
        _ = &mut notified => {
            recv_stream.stop(ctx.stop_code.load(Ordering::Acquire));
            drop(guard);
            ctx.ownership.end_direct_read_consumed();
            return Err(wt_from_reason("E_STREAM_RESET"));
        }
    };
    let read_result = match result {
        Ok(value) => value,
        Err(error) => {
            drop(guard);
            ctx.ownership.end_direct_read_consumed();
            return Err(StreamFault::from_quic_read(&error).into_napi());
        }
    };
    let Some(chunk_bytes) = read_result.map(|chunk| chunk.bytes) else {
        drop(guard);
        ctx.ownership.end_direct_read_consumed();
        return Ok(Some(None));
    };
    let n = chunk_bytes.len();
    if let Some(ref b) = budget {
        if should_reset_on_oversized_chunk(n as u64, &Some(b.clone())) {
            recv_stream.stop(0);
            drop(guard);
            ctx.ownership.end_direct_read_consumed();
            return Err(wt_from_reason("E_STREAM_RESET"));
        }
        let reserved = {
            let _probe = await_probe::enter(&await_probe::DIRECT_BUDGET_WAIT);
            tokio::select! {
                reserved = b.reserve_or_wait(n as u64) => reserved,
                // A wait dropped here has reserved nothing.
                _ = &mut notified => {
                    recv_stream.stop(ctx.stop_code.load(Ordering::Acquire));
                    drop(guard);
                    ctx.ownership.end_direct_read_consumed();
                    return Err(wt_from_reason("E_STREAM_RESET"));
                }
            }
        };
        if !reserved {
            recv_stream.stop(0);
            drop(guard);
            ctx.ownership.end_direct_read_consumed();
            return Err(wt_from_reason("E_BACKPRESSURE_TIMEOUT"));
        }
    }
    if ctx.read_aborted.load(Ordering::Acquire) {
        if let Some(ref b) = budget {
            b.release(n as u64);
        }
        recv_stream.stop(ctx.stop_code.load(Ordering::Acquire));
        drop(guard);
        ctx.ownership.end_direct_read_consumed();
        return Err(wt_from_reason("E_STREAM_RESET"));
    }

    let mut total = n;
    let mut chunks = vec![StreamChunk::new_shared(
        chunk_bytes,
        budget.clone(),
        n as u64,
    )];
    while total < max_bytes {
        let want = (max_bytes - total).min(STREAM_READ_BUFFER_BYTES);
        // Reserve before reading, never after: reserving afterwards would leave
        // a chunk in hand with nowhere to account it, and parking on the budget
        // mid-batch is exactly the wait this lever exists to remove. The excess
        // over what the read actually yields is given straight back.
        if let Some(ref b) = budget {
            if !b.try_reserve(want as u64) {
                break;
            }
        }
        let polled = poll_once(recv_stream.quic_stream_mut().read_chunk(want, true));
        // Pending means nothing more is queued, and EOF genuinely is sticky in
        // quinn — both end the batch with nothing to carry. A reset is not
        // sticky, so polling it consumed it: latch it for the next read instead
        // of dropping it, which would downgrade a reset to a clean EOF.
        let step = classify_batch_poll(polled);
        let chunk_bytes = match step {
            BatchStep::Take(bytes) => bytes,
            BatchStep::Stop => {
                if let Some(ref b) = budget {
                    b.release(want as u64);
                }
                break;
            }
            BatchStep::Terminal(fault) => {
                if let Some(ref b) = budget {
                    b.release(want as u64);
                }
                ctx.deferred_terminal.set(fault);
                break;
            }
        };
        let taken = chunk_bytes.len();
        if let Some(ref b) = budget {
            b.release((want - taken) as u64);
        }
        total += taken;
        chunks.push(StreamChunk::new_shared(
            chunk_bytes,
            budget.clone(),
            taken as u64,
        ));
    }

    let batch = CoalescedChunks::new(chunks);
    ctx.direct_bytes_consumed
        .fetch_add(total as u64, Ordering::Relaxed);
    let mut deferred = ctx
        .deferred_recv
        .lock()
        .map_err(|_| napi::Error::from_reason("E_INTERNAL: deferred stream lock poisoned"))?;
    if ctx.read_aborted.load(Ordering::Acquire) {
        recv_stream.stop(ctx.stop_code.load(Ordering::Acquire));
        drop(guard);
        ctx.ownership.end_direct_read_consumed();
    } else {
        *deferred = Some((recv_stream, guard));
        ctx.ownership.end_direct_read_keep();
    }
    Ok(Some(Some(batch)))
}
