//! An operation from its submit to its last poll.

use super::{Ending, Ring, State};
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll, Waker};

/// A slot taken for an operation that has not started. Dropped, it is free
/// again and nothing completes.
pub(crate) struct Reservation<T: Send + 'static> {
    pub(super) ring: Arc<Ring<T>>,
    pub(super) place: u32,
    pub(super) op: u64,
    pub(super) started: bool,
}

impl<T: Send + 'static> Reservation<T> {
    pub(crate) fn op(&self) -> u64 {
        self.op
    }

    /// Starts the operation and polls it once here. What is still pending
    /// comes back as a driver, for the caller to spawn.
    pub(crate) fn start(
        mut self,
        user: u64,
        task: impl Future<Output = T> + Send + 'static,
    ) -> Option<Driver<T>> {
        self.started = true;
        let ring = Arc::clone(&self.ring);
        {
            let mut slot = ring.slots[self.place as usize].lock();
            slot.user = user;
            slot.state = State::Running {
                task: Box::pin(task),
                driver: None,
            };
        }
        // The queue may have ended since the reservation. Whoever ended it
        // either saw this operation running or is seen here.
        if let Some(ending) = ring.ended() {
            ring.cancel_with(self.op, ending);
            return None;
        }
        let driver = Driver { ring, op: self.op };
        let mut nobody = Context::from_waker(Waker::noop());
        match driver.ring.poll(driver.op, &mut nobody, false) {
            Poll::Ready(()) => None,
            Poll::Pending => Some(driver),
        }
    }
}

impl<T: Send + 'static> Drop for Reservation<T> {
    fn drop(&mut self) {
        if !self.started {
            self.ring.give_back(&[self.place]);
        }
    }
}

/// Polls one pending operation until it is over. Dropped before that, as when
/// its runtime stops, it ends the operation.
pub(crate) struct Driver<T: Send + 'static> {
    ring: Arc<Ring<T>>,
    op: u64,
}

impl<T: Send + 'static> Future for Driver<T> {
    type Output = ();

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<()> {
        self.ring.poll(self.op, cx, true)
    }
}

impl<T: Send + 'static> Drop for Driver<T> {
    fn drop(&mut self) {
        self.ring.cancel_with(self.op, Ending::EngineStopped);
    }
}
