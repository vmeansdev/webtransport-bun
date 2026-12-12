//! The write loop both send-half handles share: reserve, enqueue, re-check.

use super::send_budget::SendChunk;
use super::*;
use napi::Result;
use std::sync::atomic::{AtomicBool, Ordering};
use tokio::sync::mpsc;

/// One send half as a write sees it.
pub(super) struct WriteTarget<'a> {
    pub(super) tx: &'a mpsc::Sender<StreamCmd>,
    pub(super) budget: Option<&'a StreamBudget>,
    pub(super) finished: &'a AtomicBool,
    pub(super) state: Option<&'a WriteState>,
}

/// Queue `bytes` for the write bridge, piece by piece within the budget.
pub(super) async fn admit_write(target: WriteTarget<'_>, bytes: Vec<u8>) -> Result<()> {
    let WriteTarget {
        tx,
        budget,
        finished,
        state,
    } = target;
    for bytes in write_pieces(bytes, budget) {
        let sz = bytes.len() as u64;
        // One deadline per piece covers both the byte reservation and the
        // command enqueue: a stalled peer fails the write at the configured
        // backpressure timeout, while a slow but draining one keeps a large
        // write moving piece by piece.
        let deadline = admission_deadline(budget);
        let reservation = match (budget, deadline) {
            // Reliable-stream backpressure: park until budget frees (lossless)
            // instead of erroring, bounded by the backpressure timeout and
            // ended by the session's end.
            (Some(b), Some(deadline)) => Some(b.reserve_for_write(sz, deadline).await?),
            _ => None,
        };
        // The chunk owns the reservation: every early return below (the
        // finish re-check, a send failure) drops it and releases the
        // global/session/stream bytes.
        let chunk = SendChunk::new(bytes, reservation);
        // Re-check after the awaited reservation: a finish or reset issued
        // during the park must still win, so the chunk is dropped instead of
        // written after the FIN. finish() and reset() set `finished` before
        // they enqueue their command, and a Data send parked on a full queue
        // was registered first, so tokio's FIFO wake keeps it ahead of a later
        // FIN. (WHATWG serializes write/close through the facade; this covers
        // the raw handle.)
        if finished.load(Ordering::Acquire) {
            return Err(ended_half_error(state));
        }
        // On timeout or send failure the chunk drops here, releasing its
        // reservation, and nothing of it is ever written.
        enqueue_before(tx, StreamCmd::Data(chunk), deadline, state, budget).await?;
        // The session may have ended while the chunk went in.
        super::state::admitted_before_end(budget)?;
    }
    Ok(())
}
