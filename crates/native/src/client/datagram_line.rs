//! The order of a client session's datagram sends that wait for the send channel.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use tokio::sync::Notify;
use tokio::time::Instant;

/// A client send waits only for room in its session's send channel. Waiting
/// sends join this line where the call is made, so they go out in call order
/// rather than in the order their futures first run, and a send that would not
/// wait still goes behind them. A place leaving from the front wakes only the
/// next one, so a long line costs one wake-up per send.
///
/// Bytes copied for sends in the line are charged to `bytes_waiting` before
/// the copy, against the session's datagram byte budget, so a caller cannot
/// pile up unbounded copies behind a full channel. Each send gives its charge
/// back when it takes its queued-byte reservation, or when its place drops,
/// so no byte is counted in both.
#[derive(Default)]
pub(crate) struct ClientSendLine {
    next_ticket: AtomicU64,
    len: AtomicUsize,
    places: Mutex<VecDeque<(u64, Arc<Notify>)>>,
    bytes_waiting: AtomicU64,
}

impl ClientSendLine {
    /// No send is waiting. One atomic load: the non-parking send checks it per
    /// datagram.
    pub(super) fn is_empty(&self) -> bool {
        self.len.load(Ordering::Acquire) == 0
    }

    /// Charges `bytes` and joins the back of the line; call it on the JS
    /// thread, at the call, before copying the payload. `None` when the charge
    /// would take the waiting bytes over `budget`. A batch (`admit_when_idle`)
    /// is let in whenever nothing is charged, so a batch larger than the
    /// budget still goes out when the line is idle.
    pub(super) fn join_charged(
        line: &Arc<Self>,
        bytes: u64,
        budget: u64,
        admit_when_idle: bool,
    ) -> Option<ClientLinePlace> {
        line.bytes_waiting
            .try_update(Ordering::AcqRel, Ordering::Acquire, |current| {
                if admit_when_idle && current == 0 {
                    return Some(bytes);
                }
                current.checked_add(bytes).filter(|next| *next <= budget)
            })
            .ok()?;
        Some(Self::join(line, bytes))
    }

    fn join(line: &Arc<Self>, charged: u64) -> ClientLinePlace {
        let turn = Arc::new(Notify::new());
        let mut places = line.places();
        let ticket = line.next_ticket.fetch_add(1, Ordering::Relaxed);
        places.push_back((ticket, Arc::clone(&turn)));
        line.len.fetch_add(1, Ordering::Release);
        ClientLinePlace {
            line: Arc::clone(line),
            ticket,
            turn,
            charged: AtomicU64::new(charged),
        }
    }

    #[cfg(test)]
    pub(super) fn bytes_waiting(&self) -> u64 {
        self.bytes_waiting.load(Ordering::Acquire)
    }

    fn places(&self) -> std::sync::MutexGuard<'_, VecDeque<(u64, Arc<Notify>)>> {
        self.places.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn front_is(&self, ticket: u64) -> bool {
        self.places().front().map(|(t, _)| *t) == Some(ticket)
    }
}

/// A send's place in its session's [`ClientSendLine`]. Dropping it leaves the
/// line and, if it was at the front, gives the next place its turn.
pub(crate) struct ClientLinePlace {
    line: Arc<ClientSendLine>,
    ticket: u64,
    turn: Arc<Notify>,
    /// What this place still holds of its charge on the line.
    charged: AtomicU64,
}

impl ClientLinePlace {
    /// Gives back `bytes` of this place's charge, once a payload of that size
    /// holds its queued-byte reservation. Never more than the place holds.
    pub(super) fn uncharge(&self, bytes: u64) {
        let Ok(held) = self
            .charged
            .try_update(Ordering::AcqRel, Ordering::Acquire, |held| {
                Some(held.saturating_sub(bytes))
            })
        else {
            return;
        };
        let given = held.min(bytes);
        if given > 0 {
            self.line.bytes_waiting.fetch_sub(given, Ordering::AcqRel);
        }
    }

    /// Waits until this place is at the front; false once `deadline` passes
    /// first.
    pub(super) async fn wait_turn(&self, deadline: Instant) -> bool {
        loop {
            if self.line.front_is(self.ticket) {
                return true;
            }
            if tokio::time::timeout_at(deadline, self.turn.notified())
                .await
                .is_err()
            {
                return self.line.front_is(self.ticket);
            }
        }
    }
}

impl Drop for ClientLinePlace {
    fn drop(&mut self) {
        self.uncharge(u64::MAX);
        let mut places = self.line.places();
        let Some(at) = places.iter().position(|(t, _)| *t == self.ticket) else {
            return;
        };
        places.remove(at);
        self.line.len.fetch_sub(1, Ordering::Release);
        if at == 0 {
            // A stored permit if the next send is not waiting yet, so its
            // turn is never missed.
            if let Some((_, next)) = places.front() {
                next.notify_one();
            }
        }
    }
}

#[tokio::test]
async fn stale_turn_notification_does_not_skip_the_front_or_end_the_wait() {
    use std::future::Future;
    use std::task::{Context, Waker};
    let line = Arc::new(ClientSendLine::default());
    let first = ClientSendLine::join(&line, 0);
    let second = ClientSendLine::join(&line, 0);
    second.turn.notify_one();
    let mut waiting =
        Box::pin(second.wait_turn(Instant::now() + std::time::Duration::from_secs(5)));
    let mut cx = Context::from_waker(Waker::noop());
    assert!(waiting.as_mut().poll(&mut cx).is_pending());
    drop(first);
    assert_eq!(waiting.as_mut().poll(&mut cx), std::task::Poll::Ready(true));
}
