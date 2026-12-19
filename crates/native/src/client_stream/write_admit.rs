//! The write loop both send-half handles share: reserve, enqueue, re-check.

use super::send_admission::Turn;
use super::send_admission_server::GlobalTier;
use super::send_budget::{SendChunk, SendReservation, Tier};
use super::write_gate::{WriteError, WriteTurn, note_write_timeout, optional};
use super::*;
use napi::Result;
use std::sync::atomic::{AtomicBool, Ordering};
use tokio::sync::mpsc;
use tokio::time::{Duration, Instant};

/// One send half as a write sees it.
#[derive(Clone, Copy)]
pub(super) struct WriteTarget<'a> {
    pub(super) tx: &'a mpsc::Sender<StreamCmd>,
    pub(super) budget: Option<&'a StreamBudget>,
    pub(super) finished: &'a AtomicBool,
    pub(super) state: &'a WriteState,
}

impl WriteTarget<'_> {
    /// The half was reset, finished, disposed or failed: no more of a write
    /// may go in.
    pub(super) fn ended(&self) -> bool {
        self.finished.load(Ordering::Acquire) || self.state.fault().is_some()
    }

    pub(super) fn ended_error(&self) -> napi::Error {
        ended_half_error(Some(self.state))
    }
}

/// Queue `bytes` for the write bridge, piece by piece within the budget,
/// holding the half's write gate throughout.
///
/// A piece is sized when it is admitted: whole up to the largest reservation
/// while nobody in the session waits, else what the session's line grants.
/// Each piece has its own deadline, covering its reservation and its
/// enqueue (and, for the first, the wait for the gate), so a write fails only
/// after a whole timeout with none of its bytes admitted, however long the
/// write as a whole takes.
pub(super) async fn admit_write(target: WriteTarget<'_>, bytes: Vec<u8>) -> Result<()> {
    let first_deadline = target.budget.map(piece_deadline);
    let mut turn = WriteTurn::take(target, first_deadline).await?;
    let outcome = admit_pieces(target, &mut turn, bytes, first_deadline).await;
    turn.end(outcome)
}

fn piece_deadline(b: &StreamBudget) -> Instant {
    Instant::now() + Duration::from_millis(b.backpressure_timeout_ms)
}

async fn admit_pieces(
    target: WriteTarget<'_>,
    turn: &mut WriteTurn<'_>,
    mut bytes: Vec<u8>,
    first_deadline: Option<Instant>,
) -> std::result::Result<(), WriteError> {
    let budget = target.budget;
    let Some(b) = budget else {
        if target.ended() {
            return Err(target.ended_error().into());
        }
        let chunk = SendChunk::new(bytes, None);
        enqueue_piece(&target, turn, chunk, None).await?;
        turn.admitted();
        return Ok(());
    };
    let len = bytes.len();
    let mut offset = 0;
    let mut next_deadline = first_deadline;
    while offset < len {
        let deadline = next_deadline.take().unwrap_or_else(|| piece_deadline(b));
        let (reservation, n) =
            reserve_piece(&target, turn, b, (len - offset) as u64, deadline).await?;
        let n = n as usize;
        // A write admitted whole is moved, not copied.
        let data = if n == len {
            std::mem::take(&mut bytes)
        } else {
            bytes[offset..offset + n].to_vec()
        };
        // The chunk owns the reservation: every early return below (the
        // finish re-check, a send failure) drops it and releases the
        // global/session/stream bytes.
        let chunk = SendChunk::new(data, Some(reservation));
        // Re-check after the awaited reservation: a finish or reset issued
        // during the park must still win, so the chunk is dropped instead of
        // written after the FIN. Once past this check, a graceful finish
        // follows the active write through its gate. An abrupt end cancels
        // even a chunk already waiting to enqueue.
        if target.ended() {
            return Err(target.ended_error().into());
        }
        // On timeout or send failure the chunk drops here, releasing its
        // reservation, and nothing of it is ever written.
        enqueue_piece(&target, turn, chunk, Some(deadline)).await?;
        turn.admitted();
        // The session may have ended while the chunk went in: the chunk is
        // not sent, whatever the queue took.
        if b.session_metrics.lifecycle.is_closed() {
            return Err(WriteError::SESSION_CLOSED);
        }
        offset += n;
    }
    Ok(())
}

/// Queue an admitted piece for the bridge. A full queue is a wait like a
/// full budget, and running out of time on it is the write's own timeout.
async fn enqueue_piece(
    target: &WriteTarget<'_>,
    turn: &mut WriteTurn<'_>,
    chunk: SendChunk,
    deadline: Option<Instant>,
) -> std::result::Result<(), WriteError> {
    let cmd = match target.tx.try_send(StreamCmd::Data(chunk)) {
        Ok(()) => return Ok(()),
        Err(mpsc::error::TrySendError::Full(cmd)) => cmd,
        Err(mpsc::error::TrySendError::Closed(_)) => return Err(target.ended_error().into()),
    };
    turn.waits();
    let session = target.budget.map(|b| &b.session_metrics.lifecycle);
    let closing = optional(session.map(|s| s.closing()));
    if session.is_some_and(|s| s.is_closed()) {
        return Err(WriteError::SESSION_CLOSED);
    }
    tokio::select! {
        biased;
        _ = closing => Err(WriteError::SESSION_CLOSED),
        _ = target.state.enqueues_cancelled() => Err(target.ended_error().into()),
        sent = target.tx.send(cmd) => sent.map_err(|_| target.ended_error().into()),
        _ = optional(deadline.map(tokio::time::sleep_until)) => {
            note_write_timeout(target);
            Err(WriteError::TIMEOUT)
        }
    }
}

/// Reserve the next piece of a write with `remaining` bytes left: whole up to
/// the largest reservation while nobody in the session or the server waits,
/// else in the session's line. Returns the reservation and its size. The
/// session's end fails it: bytes freed by writes the end cut off must not
/// admit data no bridge would send. So does the half's end, at once.
async fn reserve_piece(
    target: &WriteTarget<'_>,
    turn: &mut WriteTurn<'_>,
    b: &StreamBudget,
    remaining: u64,
    deadline: Instant,
) -> std::result::Result<(SendReservation, u64), WriteError> {
    let session = &b.session_metrics.lifecycle;
    if session.is_closed() {
        return Err(WriteError::SESSION_CLOSED);
    }
    if target.ended() {
        return Err(target.ended_error().into());
    }
    let line = &b.session_metrics.stream_send_line;
    let server = &b.server_metrics.stream_send_line;
    let whole = remaining.min(b.max_reservation());
    // A disabled budget can never make progress. Refuse before joining or
    // waking either line, including when another stream is already waiting.
    if whole == 0 {
        return Err(crate::error::from_code(
            crate::error::WtCode::ELimitExceeded,
            "stream write budget cannot admit a byte",
        )
        .into());
    }
    // A fast path refused for any reason joins the line, even when the refusal
    // came from another write's bytes on their way back: the join wakes the
    // first ready place, so no refusal goes unannounced.
    let fast = line.is_empty() && server.is_empty();
    let granted = match fast.then(|| b.try_reserve_send(whole)) {
        Some(Ok(reservation)) => {
            // A session joined the server line after the check above; these
            // bytes may have left the front session unable to take a step,
            // and no release may be coming to find that out.
            server.wake_front();
            (reservation, whole)
        }
        _ => park(target, turn, b, remaining, deadline).await?,
    };
    // Bytes the end freed were released after the flag was set; the
    // reservation gives them back as it drops, outside the line's lock.
    if session.is_closed() {
        return Err(WriteError::SESSION_CLOSED);
    }
    Ok(granted)
}

/// Wait in the session's line until this place is the first ready one, its
/// session may take global bytes and its ask fits, the session or the half
/// ends, or the deadline passes after one last attempt. Every wake comes from
/// a join, a leave or a release, in this session's line or the server's.
/// The first time it has to wait, the write counts a wait.
async fn park(
    target: &WriteTarget<'_>,
    write: &mut WriteTurn<'_>,
    b: &StreamBudget,
    remaining: u64,
    deadline: Instant,
) -> std::result::Result<(SendReservation, u64), WriteError> {
    let session = &b.session_metrics.lifecycle;
    let tier = GlobalTier {
        session: &b.session_metrics,
        server: &b.server_metrics.stream_send_line,
    };
    let place = b.session_metrics.stream_send_line.join_tiered(
        b.stream_room(),
        remaining,
        StreamBudget::half(b.max_session),
        tier,
    );
    let mut expired = false;
    loop {
        let closing = session.closing();
        let ended = target.state.ended.notified();
        let turn = place.turn().notified();
        tokio::pin!(closing, ended, turn);
        if session.is_closed() {
            return Err(WriteError::SESSION_CLOSED);
        }
        if target.ended() {
            return Err(target.ended_error().into());
        }
        let attempt = place.try_turn(
            || b.shared_send_room(),
            |ask| {
                b.try_reserve_send(ask)
                    .map(|reservation| (reservation, ask))
            },
        );
        match attempt {
            Turn::Granted(granted) => return Ok(granted),
            Turn::Refused(tier) => {
                // The gate keeps every other write off this stream, and the
                // ask never exceeds the stream's room, read under the line's
                // lock, which only releases can grow.
                debug_assert_ne!(tier, Tier::Stream, "a ready place refused by its stream");
            }
            Turn::NotYours => {}
        }
        if expired {
            note_write_timeout(target);
            return Err(WriteError::TIMEOUT);
        }
        write.waits();
        tokio::select! {
            _ = &mut turn => {}
            _ = &mut closing => {}
            _ = &mut ended => {}
            _ = tokio::time::sleep_until(deadline) => {}
        }
        expired = Instant::now() >= deadline;
    }
}
