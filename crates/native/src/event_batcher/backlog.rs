//! How many batches the host has been handed and not yet taken.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

/// Batches handed to the host that it has not taken yet. A host's own queue
/// may be unbounded, so this count is what keeps a stalled host from growing
/// it.
pub(crate) struct Backlog {
    pending: AtomicUsize,
    /// The host is gone: what is pending is never taken, so nobody waits.
    gone: AtomicBool,
    taken: tokio::sync::Notify,
}

impl Backlog {
    pub(crate) fn new() -> Arc<Self> {
        Arc::new(Self {
            pending: AtomicUsize::new(0),
            gone: AtomicBool::new(false),
            taken: tokio::sync::Notify::new(),
        })
    }

    pub(crate) fn pending(&self) -> usize {
        self.pending.load(Ordering::Acquire)
    }

    /// Count a batch in before `call` can hand it to the host, and out again
    /// when `call` says it was refused: a refused batch is never taken.
    pub(crate) fn hand_over(&self, call: impl FnOnce() -> bool) {
        self.queued();
        if !call() {
            self.taken();
        }
    }

    fn queued(&self) {
        self.pending.fetch_add(1, Ordering::AcqRel);
    }

    fn taken(&self) {
        self.pending.fetch_sub(1, Ordering::AcqRel);
        self.taken.notify_waiters();
    }

    /// Nothing more is ever taken.
    pub(crate) fn close(&self) {
        self.gone.store(true, Ordering::Release);
        self.taken.notify_waiters();
    }

    pub(crate) async fn room(&self, limit: usize) {
        loop {
            let taken = self.taken.notified();
            tokio::pin!(taken);
            taken.as_mut().enable();
            if self.gone.load(Ordering::Acquire) || self.pending() < limit {
                return;
            }
            taken.await;
        }
    }
}

/// The host's share of a backlog, held wherever it takes batches. Dropping it
/// says nothing more is ever taken, which ends every wait.
pub(crate) struct BacklogTaker(Arc<Backlog>);

impl BacklogTaker {
    pub(crate) fn new(backlog: Arc<Backlog>) -> Self {
        Self(backlog)
    }

    /// One batch taken.
    pub(crate) fn taken(&self) {
        self.0.taken();
    }
}

impl Drop for BacklogTaker {
    fn drop(&mut self) {
        self.0.close();
    }
}
