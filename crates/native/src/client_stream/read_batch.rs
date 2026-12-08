//! Bridged batch reads, DirectReadCtx, TerminalLatch, and batch poll classification.

use super::*;
use crate::error::from_reason as wt_from_reason;
use crate::read_ownership::ReadOwnership;
use crate::stream_fault::StreamFault;
use napi::Result;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use tokio::sync::{mpsc, Mutex as TokioMutex, Notify};

pub(super) struct BridgeReadCtx<'a> {
    pub(super) read_rx: &'a Mutex<Option<Arc<TokioMutex<mpsc::Receiver<StreamChunk>>>>>,
    pub(super) read_error_slot: Option<&'a ReadErrorSlot>,
    pub(super) deferred_read_error_slot: &'a Mutex<Option<ReadErrorSlot>>,
    pub(super) read_abort: &'a Notify,
    pub(super) read_aborted: &'a AtomicBool,
}

/// Take everything already queued on a receive bridge, up to `max_bytes`.
///
/// Parks only for the first chunk — H7's rule: no timer, no fill wait, so a
/// batch is exactly what had already arrived by the time the first chunk did.
/// A closed channel is never consumed here: `try_recv` leaves the terminal
/// state on the receiver, so the next read re-observes it as EOF or the stored
/// error code. Bytes first, terminal event separate, never merged.
pub(super) async fn read_bridge_batch(
    ctx: BridgeReadCtx<'_>,
    max_bytes: usize,
) -> Result<Option<CoalescedChunks>> {
    let read_rx = ctx
        .read_rx
        .lock()
        .map_err(|_| napi::Error::from_reason("E_INTERNAL: stream read lock poisoned"))?
        .as_ref()
        .cloned()
        .ok_or_else(|| wt_from_reason("E_STREAM_RESET"))?;
    let mut rx = read_rx.lock().await;
    let read_abort = ctx.read_abort.notified();
    tokio::pin!(read_abort);
    if ctx.read_aborted.load(Ordering::Acquire) {
        return Err(wt_from_reason("E_STREAM_RESET"));
    }
    let first = tokio::select! {
        value = rx.recv() => value,
        _ = &mut read_abort => {
            return Err(wt_from_reason("E_STREAM_RESET"));
        }
    };
    let Some(first) = first else {
        let deferred_slot = ctx
            .deferred_read_error_slot
            .lock()
            .ok()
            .and_then(|guard| guard.clone());
        if let Some(slot) = ctx.read_error_slot.or(deferred_slot.as_ref()) {
            if let Ok(guard) = slot.lock() {
                if let Some(fault) = *guard {
                    return Err(fault.into_napi());
                }
            }
        }
        return Ok(None);
    };

    let mut total = first.as_bytes().len();
    let mut chunks = vec![first];
    while total < max_bytes {
        let Ok(chunk) = rx.try_recv() else {
            break;
        };
        total += chunk.as_bytes().len();
        chunks.push(chunk);
    }
    Ok(Some(CoalescedChunks::new(chunks)))
}

/// The pieces of a receive handle a deferred-direct batch read needs.
pub(super) struct DirectReadCtx<'a> {
    pub(super) ownership: &'a ReadOwnership,
    pub(super) deferred_recv: &'a Mutex<Option<(wtransport::RecvStream, StreamGuard)>>,
    pub(super) budget: &'a Mutex<Option<StreamBudget>>,
    pub(super) deferred_budget: &'a Mutex<Option<DeferredStreamBudgetConfig>>,
    pub(super) read_abort: &'a Notify,
    pub(super) read_aborted: &'a AtomicBool,
    /// The code a STOP_SENDING asked for: a direct read it aborts stops the
    /// stream it holds with this, not 0.
    pub(super) stop_code: &'a AtomicU32,
    pub(super) deferred_terminal: &'a TerminalLatch,
    /// Bytes handed to JS by deferred-direct reads; the base a later native
    /// sink resumes its `streamByteOffset` from (RFC_STREAM_SINK §6).
    pub(super) direct_bytes_consumed: &'a AtomicU64,
}

/// Where the terminal event of a deferred-direct stream is remembered when a
/// batch runs into it while it still has bytes to hand back.
///
/// The batch contract is bytes-then-terminal: a batch that meets EOF or a reset
/// delivers the bytes it has and leaves the terminal event for the next call.
/// For EOF that needs no bookkeeping — quinn latches `all_data_read` and every
/// later read re-reports `Ok(None)`. A reset is *not* sticky the same way:
/// `poll_read_generic` sets `all_data_read` alongside `reset` on the no-data
/// reset branch and then short-circuits on `all_data_read` before it ever
/// consults `reset`, so the second read of a reset stream reports a clean EOF.
/// Reading the error is therefore consuming it, and the batch loop has to hold
/// on to what it consumed.
///
/// Sticky by construction: the first terminal code wins and is never cleared,
/// so every read after the batch that swallowed it reports the same event
/// rather than a truncation dressed up as a clean end of stream.
#[derive(Default)]
pub(super) struct TerminalLatch(Mutex<Option<StreamFault>>);

impl TerminalLatch {
    /// Remember `fault` unless something terminal is already remembered.
    pub(super) fn set(&self, fault: StreamFault) {
        if let Ok(mut slot) = self.0.lock() {
            slot.get_or_insert(fault);
        }
    }

    /// The remembered terminal fault, if a batch consumed one.
    pub(super) fn get(&self) -> Option<StreamFault> {
        self.0.lock().ok().and_then(|slot| *slot)
    }
}

/// What one poll of the batch loop's `read_chunk` means for the batch.
pub(super) enum BatchStep {
    /// Bytes to add to the batch.
    Take(bytes::Bytes),
    /// Nothing more is available right now; end the batch, nothing consumed.
    Stop,
    /// A terminal event was consumed by this poll. End the batch, hand back the
    /// bytes already collected, and remember the code for the next read.
    Terminal(StreamFault),
}

/// Classify a single `poll_once(read_chunk(..))` result.
///
/// `Pending` and EOF end the batch with nothing to remember. An `Err` is the
/// case the lever originally dropped on the floor: polling it to completion
/// consumes it, so it must be carried out of the loop rather than discarded.
pub(super) fn classify_batch_poll(
    polled: Option<
        std::result::Result<Option<wtransport::quinn::Chunk>, wtransport::quinn::ReadError>,
    >,
) -> BatchStep {
    match polled {
        None => BatchStep::Stop,
        Some(Ok(None)) => BatchStep::Stop,
        Some(Ok(Some(chunk))) => BatchStep::Take(chunk.bytes),
        Some(Err(error)) => BatchStep::Terminal(StreamFault::from_quic_read(&error)),
    }
}
