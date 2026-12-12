//! The send half's byte budget: its counters, tiered reservation, and partial release.

use super::*;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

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
    pub(super) fn try_reserve_send(&self, n: u64) -> Result<SendReservation, Tier> {
        let session = self.session_counter();
        let global = self.global_counter();
        if !Self::try_counter(&self.stream_queued, n, self.max_stream) {
            return Err(Tier::Stream);
        }
        if !Self::try_counter(session, n, Self::half(self.max_session)) {
            self.stream_queued.fetch_sub(n, Ordering::Release);
            return Err(Tier::Session);
        }
        if !Self::try_counter(global, n, Self::half(self.max_global)) {
            session.fetch_sub(n, Ordering::Release);
            self.stream_queued.fetch_sub(n, Ordering::Release);
            return Err(Tier::Global);
        }
        Ok(SendReservation {
            budget: self.clone(),
            left: n,
        })
    }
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
            self.budget.release(part);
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
    data: Vec<u8>,
    reservation: Option<SendReservation>,
}

impl SendChunk {
    pub(super) fn new(data: Vec<u8>, reservation: Option<SendReservation>) -> Self {
        Self { data, reservation }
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
