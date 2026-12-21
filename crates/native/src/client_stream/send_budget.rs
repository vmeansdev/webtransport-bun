//! The send half's byte budget: its counters, tiered reservation, and partial release.

use super::send_admission::StreamRoom;
use super::*;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

/// The step in which the write bridge gives back send bytes the transport has
/// accepted.
pub(super) const SEND_STEP_BYTES: usize = 16 * 1024;

/// The tier that refused a send reservation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Tier {
    Stream,
    Session,
    Global,
}

impl StreamBudget {
    /// The budget the send direction of the same stream reserves against: the
    /// same limits, its own per-stream counter and notifier, and the send
    /// halves of the session and global caps.
    pub fn for_send(&self) -> StreamBudget {
        StreamBudget {
            stream_queued: Arc::new(AtomicU64::new(0)),
            capacity_notify: StreamBudget::new_notify(),
            direction: BudgetDirection::Send,
            ..self.clone()
        }
    }

    /// Reserve `n` send bytes, narrowest tier first, so a stream or session
    /// refusal never takes and gives back global bytes other sessions wait on.
    /// A refusal rolls back the tiers already taken.
    ///
    /// The rollbacks wake nobody. A fast-path write refused here, possibly by
    /// another write's bytes on their way back, always joins the session line,
    /// and joining wakes its first ready place.
    pub(super) fn try_reserve_send(&self, n: u64) -> Result<SendReservation, Tier> {
        let session = self.session_counter();
        let global = self.global_counter();
        if !take(&self.stream_queued, n, self.max_stream) {
            return Err(Tier::Stream);
        }
        if !take(session, n, Self::half(self.max_session)) {
            self.stream_queued.fetch_sub(n, Ordering::SeqCst);
            return Err(Tier::Session);
        }
        if !take(global, n, Self::half(self.max_global)) {
            session.fetch_sub(n, Ordering::SeqCst);
            self.stream_queued.fetch_sub(n, Ordering::SeqCst);
            return Err(Tier::Global);
        }
        Ok(SendReservation {
            budget: self.clone(),
            left: n,
        })
    }

    /// Give back send bytes and offer them to the first ready write waiting in
    /// the session's line, then, with that line's lock let go, to the session
    /// at the front of the server's line. The counters fall before either
    /// line's length is read, all SeqCst: a write that joins after that read
    /// finds the bytes on its next attempt.
    pub(super) fn release_send(&self, n: u64) {
        self.stream_queued.fetch_sub(n, Ordering::SeqCst);
        self.session_counter().fetch_sub(n, Ordering::SeqCst);
        self.global_counter().fetch_sub(n, Ordering::SeqCst);
        self.session_metrics.stream_send_line.wake();
        self.server_metrics.stream_send_line.wake_front();
    }

    /// Room on the session and global send halves, whichever is less.
    pub(super) fn shared_send_room(&self) -> u64 {
        let session = Self::half(self.max_session)
            .saturating_sub(self.session_counter().load(Ordering::SeqCst));
        let global = Self::half(self.max_global)
            .saturating_sub(self.global_counter().load(Ordering::SeqCst));
        session.min(global)
    }

    /// What a waiting write needs to know about this stream.
    pub(super) fn stream_room(&self) -> StreamRoom {
        StreamRoom {
            queued: Arc::clone(&self.stream_queued),
            cap: self.max_stream,
            max_reservation: self.max_reservation(),
        }
    }
}

/// Take `n` from `counter` if it stays within `max`. SeqCst, including the
/// read of a refusal: see [`StreamBudget::release_send`].
fn take(counter: &AtomicU64, n: u64, max: u64) -> bool {
    counter
        .try_update(Ordering::SeqCst, Ordering::SeqCst, |c| {
            c.checked_add(n)
                .and_then(|next| (next <= max).then_some(next))
        })
        .is_ok()
}

/// Send bytes held on all three tiers, given back in parts as the transport
/// accepts them and in full, for whatever is left, on drop.
pub(super) struct SendReservation {
    budget: StreamBudget,
    left: u64,
}

impl SendReservation {
    /// Bytes still held.
    #[cfg(test)]
    pub(super) fn left(&self) -> u64 {
        self.left
    }

    /// Give back up to `n` of the bytes still held; returns how many were.
    pub(super) fn release_part(&mut self, n: u64) -> u64 {
        let part = n.min(self.left);
        if part > 0 {
            self.left -= part;
            self.budget.release_send(part);
        }
        part
    }
}

impl Drop for SendReservation {
    fn drop(&mut self) {
        self.release_part(self.left);
    }
}

/// Outbound stream data and the send bytes it holds until the bridge has
/// written it. Dropped unwritten (a failed write, a reset, a drained queue),
/// it gives back whatever it still holds.
pub(crate) struct SendChunk {
    data: bytes::Bytes,
    reservation: Option<SendReservation>,
}

impl SendChunk {
    pub(super) fn new(data: impl Into<bytes::Bytes>, reservation: Option<SendReservation>) -> Self {
        Self {
            data: data.into(),
            reservation,
        }
    }

    pub(super) fn as_bytes(&self) -> &[u8] {
        &self.data
    }

    /// Give back `n` of the bytes this chunk holds, once the transport has
    /// accepted them.
    pub(super) fn release_part(&mut self, n: usize) {
        if let Some(reservation) = &mut self.reservation {
            reservation.release_part(n as u64);
        }
    }

    /// Mark the chunk's session ended. A bridge whose write failed because the
    /// session went calls this before the chunk drops, so a write its freed
    /// bytes admit sees the end.
    pub(super) fn end_session(&self) {
        if let Some(reservation) = &self.reservation {
            reservation.budget.session_metrics.lifecycle.close();
        }
    }
}
