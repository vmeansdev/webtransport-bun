//! The write loop both send-half handles share: reserve, enqueue, re-check.

use super::send_admission::Turn;
use super::send_budget::{SendChunk, SendReservation, Tier};
use super::state::session_closed_error;
use super::*;
use napi::Result;
use std::sync::atomic::{AtomicBool, Ordering};
use tokio::sync::mpsc;
use tokio::time::Instant;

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
            (Some(b), Some(deadline)) => Some(reserve_piece(b, sz, deadline).await?),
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

/// Reserve `n` send bytes for one piece: at once while nobody in the session
/// waits, else in the session's line. The session's end fails it: bytes
/// freed by writes the end cut off must not admit data no bridge would send.
async fn reserve_piece(b: &StreamBudget, n: u64, deadline: Instant) -> Result<SendReservation> {
    let session = &b.session_metrics.lifecycle;
    if session.is_closed() {
        return Err(session_closed_error());
    }
    let line = &b.session_metrics.stream_send_line;
    // A fast path refused for any reason joins the line, even when the refusal
    // came from another write's bytes on their way back: the join wakes the
    // first ready place, so no refusal goes unannounced.
    let reservation = match line.is_empty().then(|| b.try_reserve_send(n)) {
        Some(Ok(reservation)) => reservation,
        _ => park(b, n, deadline).await?,
    };
    // Bytes the end freed were released after the flag was set; the
    // reservation gives them back as it drops, outside the line's lock.
    if session.is_closed() {
        return Err(session_closed_error());
    }
    Ok(reservation)
}

/// Wait in the session's line until this place is the first ready one and
/// its piece fits, the session ends, or the deadline passes after one last
/// attempt. A global refusal is not announced to this session's line, so it
/// re-checks every [`BUDGET_POLL_INTERVAL`]; every other wake comes from a
/// join, a leave or a release.
async fn park(b: &StreamBudget, n: u64, deadline: Instant) -> Result<SendReservation> {
    let session = &b.session_metrics.lifecycle;
    // Until a piece is sized by the line's ask, the place is ready only once
    // its stream has room for the whole piece: ready on a step's room, it
    // would stay first while its own stream refused it, and hold back every
    // place behind.
    let mut room = b.stream_room();
    room.cap = room
        .cap
        .saturating_sub(n - super::send_admission::floor(n, room.max_reservation));
    let place = b.session_metrics.stream_send_line.join(room, n);
    let mut expired = false;
    loop {
        let closing = session.closing();
        let turn = place.turn().notified();
        tokio::pin!(closing, turn);
        if session.is_closed() {
            return Err(session_closed_error());
        }
        let poll = match place.try_turn(|| b.shared_send_room(), |_| b.try_reserve_send(n)) {
            Turn::Granted(reservation) => return Ok(reservation),
            Turn::Refused(Tier::Global) => true,
            Turn::Refused(_) | Turn::NotYours => false,
        };
        if expired {
            b.note_backpressure_timeout();
            return Err(crate::error::from_reason("E_BACKPRESSURE_TIMEOUT"));
        }
        let wake_by = if poll {
            deadline.min(Instant::now() + BUDGET_POLL_INTERVAL)
        } else {
            deadline
        };
        tokio::select! {
            _ = &mut turn => {}
            _ = &mut closing => {}
            _ = tokio::time::sleep_until(wake_by) => {}
        }
        expired = Instant::now() >= deadline;
    }
}
