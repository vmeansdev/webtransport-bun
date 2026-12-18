//! The per-session datagram send line that keeps parked sends in call order.

use super::{DatagramCapacityError, SessionMetrics};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use tokio::sync::Notify;

/// The order of a session's datagram sends that may wait for budget. Only the
/// send at the front takes budget, and a send that would not wait still goes
/// behind any that are waiting, so datagrams leave in the order they were sent.
/// Every waiter wakes on each release (`notify_waiters`) and races for the
/// budget; without the line the winner was arbitrary.
#[derive(Default)]
pub struct DatagramSendLine {
    next_ticket: AtomicU64,
    len: AtomicU64,
    tickets: StdMutex<std::collections::VecDeque<u64>>,
}

impl DatagramSendLine {
    /// No send is waiting. One atomic load: the non-parking send checks it per
    /// datagram.
    pub fn is_empty(&self) -> bool {
        self.len.load(Ordering::Acquire) == 0
    }

    fn tickets(&self) -> std::sync::MutexGuard<'_, std::collections::VecDeque<u64>> {
        self.tickets.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// A datagram send's place in its session's [`DatagramSendLine`], and the
/// payload bytes it has charged to `datagram_bytes_waiting` while it waits.
/// Dropping it leaves the line, gives the charge back and wakes the session's
/// waiters so the next send can move to the front.
pub struct SendLinePlace {
    session_metrics: Arc<SessionMetrics>,
    session_notify: Arc<Notify>,
    ticket: u64,
    waiting_bytes: AtomicU64,
    pub(super) parked_at_call: bool,
}

impl SendLinePlace {
    /// Joins the back of the line. Call it where the send is made, not where
    /// its future first runs, so the line keeps the caller's order.
    pub fn join(session_metrics: &Arc<SessionMetrics>, session_notify: &Arc<Notify>) -> Self {
        let line = &session_metrics.datagram_send_line;
        let mut tickets = line.tickets();
        let ticket = line.next_ticket.fetch_add(1, Ordering::Relaxed);
        tickets.push_back(ticket);
        line.len.fetch_add(1, Ordering::Release);
        Self {
            session_metrics: Arc::clone(session_metrics),
            session_notify: Arc::clone(session_notify),
            ticket,
            waiting_bytes: AtomicU64::new(0),
            parked_at_call: false,
        }
    }

    /// Joins the back of the line charged with a whole batch's payload bytes,
    /// at the call and before the batch is copied. Refused when the charge
    /// would take the session's waiting bytes past `cap`, unless nothing is
    /// charged, so a batch larger than `cap` still goes out on an idle session.
    pub fn join_charged_batch(
        session_metrics: &Arc<SessionMetrics>,
        session_notify: &Arc<Notify>,
        bytes: u64,
        cap: u64,
    ) -> Result<Self, DatagramCapacityError> {
        session_metrics
            .datagram_bytes_waiting
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |current| {
                if current == 0 {
                    return Some(bytes);
                }
                current.checked_add(bytes).filter(|next| *next <= cap)
            })
            .map_err(|_| DatagramCapacityError::QueueFull)?;
        let place = Self::join(session_metrics, session_notify);
        place.waiting_bytes.store(bytes, Ordering::Relaxed);
        Ok(place)
    }

    pub fn is_front(&self) -> bool {
        self.session_metrics.datagram_send_line.tickets().front() == Some(&self.ticket)
    }

    /// Single sends can already be waiting before their future first runs.
    /// Batch tickets also join at the call, but may have immediate credit.
    /// Zero-byte sends can wait behind a predecessor, so bytes alone cannot
    /// identify which situation applies.
    pub(crate) fn park_at_call(
        &mut self,
        metrics: &super::ServerMetrics,
        bytes: u64,
        cap: u64,
    ) -> Result<(), DatagramCapacityError> {
        self.charge(bytes, cap)?;
        self.parked_at_call = true;
        metrics
            .backpressure_wait_count
            .fetch_add(1, Ordering::Relaxed);
        Ok(())
    }

    /// Charges `bytes` as waiting, unless already charged; refused when the
    /// session's waiting bytes would pass `cap`.
    pub fn charge(&self, bytes: u64, cap: u64) -> std::result::Result<(), DatagramCapacityError> {
        if self.waiting_bytes.load(Ordering::Relaxed) != 0 {
            return Ok(());
        }
        self.session_metrics
            .datagram_bytes_waiting
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |current| {
                current
                    .checked_add(bytes)
                    .and_then(|next| (next <= cap).then_some(next))
            })
            .map_err(|_| DatagramCapacityError::QueueFull)?;
        self.waiting_bytes.store(bytes, Ordering::Relaxed);
        Ok(())
    }

    /// Gives back up to `bytes` of what this place charged, once a payload of
    /// that size holds its queued-byte reservation; the place stays.
    pub fn uncharge(&self, bytes: u64) {
        let Ok(held) =
            self.waiting_bytes
                .try_update(Ordering::Relaxed, Ordering::Relaxed, |held| {
                    Some(held.saturating_sub(bytes))
                })
        else {
            return;
        };
        let given = held.min(bytes);
        if given != 0 {
            self.session_metrics
                .datagram_bytes_waiting
                .fetch_sub(given, Ordering::Relaxed);
        }
    }
}

impl Drop for SendLinePlace {
    fn drop(&mut self) {
        self.uncharge(u64::MAX);
        let line = &self.session_metrics.datagram_send_line;
        let was_front = {
            let mut tickets = line.tickets();
            match tickets.iter().position(|t| *t == self.ticket) {
                Some(at) => {
                    tickets.remove(at);
                    line.len.fetch_sub(1, Ordering::Release);
                    at == 0
                }
                None => false,
            }
        };
        // Only the front's leaving lets another send move up.
        if was_front {
            self.session_notify.notify_waiters();
        }
    }
}
