//! Native black-hole stream discard state per session direction.

use super::*;

/// Shared result state for one native black-hole stream drain direction.
///
/// Keep the completion counter, first error, and waiter notification in one
/// allocation. The accept loop and the N-API waiter both clone the enclosing
/// state for every session; splitting these fields into separate `Arc`s made
/// short-lived load streams needlessly fragment the process allocator.
struct StreamDiscardShared {
    completed: AtomicU64,
    // Publish the cumulative count and first diagnostic under one lock.
    // Box<str> leaves room for the count without growing the 64-bit slot.
    error: StdMutex<Option<(u64, Box<str>)>>,
    notify: Notify,
}

/// Native black-hole stream state used by bounded load/evidence drains.
///
/// Enabling this state lets the QUIC accept loop consume future streams
/// directly instead of allocating a N-API handle and an accept-queue entry for
/// every stream. The state is session-owned and disappears with the registry
/// entry; it is not part of the public WebTransport API.
#[derive(Clone)]
pub struct StreamDiscardState {
    enabled: Arc<AtomicBool>,
    shared: Arc<StreamDiscardShared>,
    closed: Arc<AtomicBool>,
}

impl StreamDiscardState {
    pub(super) fn new(closed: Arc<AtomicBool>) -> Self {
        Self {
            enabled: Arc::new(AtomicBool::new(false)),
            shared: Arc::new(StreamDiscardShared {
                completed: AtomicU64::new(0),
                error: StdMutex::new(None),
                notify: Notify::new(),
            }),
            closed,
        }
    }

    pub fn enable(&self) {
        self.enabled.store(true, Ordering::Release);
        self.shared.notify.notify_waiters();
    }

    pub fn is_enabled(&self) -> bool {
        self.enabled.load(Ordering::Acquire)
    }

    pub fn is_closed(&self) -> bool {
        self.closed.load(Ordering::Acquire)
    }

    pub fn completed(&self) -> u64 {
        self.shared.completed.load(Ordering::Acquire)
    }

    pub(crate) fn failures(&self) -> (u64, Option<String>) {
        let slot = self.shared.error.lock().unwrap_or_else(|e| e.into_inner());
        match slot.as_ref() {
            None => (0, None),
            Some((count, first)) => (*count, Some(first.to_string())),
        }
    }

    #[cfg(test)]
    pub fn error(&self) -> Option<String> {
        self.failures().1
    }

    pub fn record(&self, result: std::result::Result<(), String>) {
        self.record_inner(result, true);
    }

    /// Record a stream consumed by the native accept loop without waking a
    /// parked N-API drain task for every stream. Direct discard callers read
    /// the cumulative counter at their bounded deadline; wrapper drains still
    /// use `record` so their queued-handle waiter remains responsive.
    pub fn record_direct(&self, result: std::result::Result<(), String>) {
        self.record_inner(result, false);
    }

    fn record_inner(&self, result: std::result::Result<(), String>, notify: bool) {
        match result {
            Ok(()) => {
                self.shared.completed.fetch_add(1, Ordering::AcqRel);
            }
            Err(error) => {
                let mut slot = self.shared.error.lock().unwrap_or_else(|e| e.into_inner());
                match slot.as_mut() {
                    Some((count, _)) => *count = count.saturating_add(1),
                    None => *slot = Some((1, error.into_boxed_str())),
                }
            }
        }
        if notify {
            self.shared.notify.notify_waiters();
        }
    }

    pub(crate) fn wake(&self) {
        self.shared.notify.notify_waiters();
    }

    /// Standalone state for tests that exercise drain behaviour without a
    /// registered session.
    #[cfg(test)]
    pub(crate) fn for_test() -> Self {
        Self::new(Arc::new(AtomicBool::new(false)))
    }
}

#[cfg(test)]
#[test]
fn direct_discard_counts_without_waking_but_wrapper_completion_wakes() {
    use std::future::Future;
    use std::task::{Context, Waker};
    let state = StreamDiscardState::for_test();
    let mut waiter = std::pin::pin!(state.shared.notify.notified());
    let mut cx = Context::from_waker(Waker::noop());
    assert!(waiter.as_mut().poll(&mut cx).is_pending());
    state.record_direct(Ok(()));
    assert_eq!(state.completed(), 1);
    assert!(waiter.as_mut().poll(&mut cx).is_pending());
    state.record(Ok(()));
    assert_eq!(state.completed(), 2);
    assert!(waiter.as_mut().poll(&mut cx).is_ready());
}
