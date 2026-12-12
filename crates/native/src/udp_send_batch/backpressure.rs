//! Ring backpressure state, control polling, and UdpPoller registration.

use super::*;

/// Ring fullness shared between producers, their pollers and the flusher.
/// One word: bit 0 is "full", the rest is a drain generation. A producer
/// that hit a full ring may only mark it full for the generation it saw
/// before the push; if the flusher drained in between, the ring is empty
/// and marking it full would park every driver with nobody left to clear.
#[derive(Default)]
pub(super) struct Backpressure {
    pub(super) state: AtomicU64,
    pub(super) next_waiter: AtomicU64,
    // Each locked waker operation inserts, removes, or takes a whole value.
    // User waker code runs after unlocking.
    pub(super) wakers: Mutex<BTreeMap<u64, Waker>>,
    pub(super) diagnostics: Option<Arc<Component>>,
    pub(super) blocked_interval: Mutex<Option<Interval>>,
    pub(super) terminal: OnceLock<StoredError>,
    // This mutex only synchronizes the condition-variable wait. The error
    // itself is immutable once published.
    pub(super) control_lock: Mutex<()>,
    pub(super) control: Condvar,
    pub(super) recv_waker: Mutex<Option<Waker>>,
}

impl Backpressure {
    pub(super) fn check(&self) -> io::Result<()> {
        match self.terminal.get() {
            Some(error) => Err(error.to_io()),
            None => Ok(()),
        }
    }

    pub(super) fn fail(&self, error: io::Error) {
        {
            let _guard = self
                .control_lock
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if self.terminal.set(StoredError::capture(&error)).is_err() {
                return;
            }
        }
        self.control.notify_all();
        self.drained();
        let recv = self
            .recv_waker
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        if let Some(waker) = recv {
            waker.wake();
        }
    }

    pub(super) fn wait_control(&self, duration: Duration) -> io::Result<()> {
        let guard = self
            .control_lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let _wait = self
            .control
            .wait_timeout_while(guard, duration, |_| self.terminal.get().is_none())
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        self.check()
    }

    pub(super) fn generation(&self) -> u64 {
        self.state.load(Ordering::Acquire) >> 1
    }

    pub(super) fn is_full(&self) -> bool {
        self.state.load(Ordering::Acquire) & 1 == 1
    }

    /// Mark the ring full unless a drain has happened since `seen`.
    pub(super) fn block(&self, seen: u64) {
        // Only the armed diagnostic path serializes episode recording with
        // drain. No per-packet registry/global histogram lock is introduced.
        let mut episode = self.diagnostics.as_ref().map(|_| {
            self.blocked_interval
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
        });
        let interval = self
            .diagnostics
            .as_ref()
            .and_then(|diag| diag.start(IntervalKind::RingFull));
        let marked = self
            .state
            .compare_exchange(
                seen << 1,
                (seen << 1) | 1,
                Ordering::AcqRel,
                Ordering::Acquire,
            )
            .is_ok();
        if marked {
            if let Some(episode) = episode.as_mut() {
                **episode = interval;
            }
        } else if let Some(interval) = interval {
            interval.reject();
        }
    }

    pub(super) fn drained(&self) {
        let mut episode = self.diagnostics.as_ref().map(|_| {
            self.blocked_interval
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
        });
        self.state
            .update(Ordering::AcqRel, Ordering::Acquire, |state| {
                ((state >> 1).wrapping_add(1)) << 1
            });
        if let Some(episode) = episode.as_mut() {
            if let Some(interval) = episode.take() {
                interval.finish();
            }
        }
        drop(episode);
        let wakers = {
            let mut registered = self
                .wakers
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(diag) = &self.diagnostics {
                diag.change_gauge(GaugeKind::WaiterRegistrations, -(registered.len() as i64));
            }
            std::mem::take(&mut *registered)
        };
        for (_, waker) in wakers {
            waker.wake();
        }
    }

    pub(super) fn unregister(&self, id: u64) {
        let removed = {
            let mut registered = self
                .wakers
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let removed = registered.remove(&id);
            if removed.is_some() {
                if let Some(diag) = &self.diagnostics {
                    diag.change_gauge(GaugeKind::WaiterRegistrations, -1);
                }
            }
            removed
        };
        drop(removed);
    }

    pub(super) fn poll_writable(&self, id: u64, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        if let Err(error) = self.check() {
            self.unregister(id);
            return Poll::Ready(Err(error));
        }
        if !self.is_full() {
            self.unregister(id);
            return Poll::Ready(Ok(()));
        }
        // Waker vtables can re-enter the readiness machinery. Clone and drop
        // outside the registry lock just as wake notifications are outside it.
        let waker = cx.waker().clone();
        let replaced = {
            let mut registered = self
                .wakers
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            match registered.entry(id) {
                std::collections::btree_map::Entry::Occupied(mut entry) => {
                    Some(entry.insert(waker))
                }
                std::collections::btree_map::Entry::Vacant(entry) => {
                    entry.insert(waker);
                    if let Some(diag) = &self.diagnostics {
                        diag.change_gauge(GaugeKind::WaiterRegistrations, 1);
                    }
                    None
                }
            }
        };
        drop(replaced);
        // Re-check after registration so a drain between the initial full
        // check and insertion cannot strand this driver, including a refill.
        if let Err(error) = self.check() {
            self.unregister(id);
            Poll::Ready(Err(error))
        } else if self.is_full() {
            Poll::Pending
        } else {
            self.unregister(id);
            Poll::Ready(Ok(()))
        }
    }
}

/// Replaces the inner socket's poller: the kernel socket is nearly always
/// writable, so polling it would spin a driver that the ring just refused.
pub(super) struct RingPoller {
    pub(super) backpressure: Arc<Backpressure>,
    registration: u64,
}

impl RingPoller {
    pub(super) fn new(backpressure: Arc<Backpressure>) -> Self {
        let registration = backpressure.next_waiter.fetch_add(1, Ordering::Relaxed);
        Self {
            backpressure,
            registration,
        }
    }
}

impl Drop for RingPoller {
    fn drop(&mut self) {
        self.backpressure.unregister(self.registration);
    }
}

impl std::fmt::Debug for RingPoller {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RingPoller").finish()
    }
}

impl UdpPoller for RingPoller {
    fn poll_writable(self: std::pin::Pin<&mut Self>, cx: &mut Context) -> Poll<io::Result<()>> {
        self.backpressure.poll_writable(self.registration, cx)
    }
}
