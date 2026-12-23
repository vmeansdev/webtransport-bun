//! Global, per-session, and per-stream byte budgets and backpressure reservation.

use super::*;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use tokio::sync::oneshot;

#[derive(Clone)]
pub struct StreamBudget {
    pub server_metrics: Arc<crate::server_metrics::ServerMetrics>,
    pub session_metrics: Arc<crate::session_registry::SessionMetrics>,
    pub stream_queued: Arc<AtomicU64>,
    pub max_global: u64,
    pub max_session: u64,
    pub max_stream: u64,
    /// Notified whenever receive budget is released, so a recv loop parked on
    /// a full budget can wake and retry instead of resetting the stream
    /// (lossless backpressure). Send releases wake the session's send line
    /// instead. Defaults via `StreamBudget::new_notify()`.
    pub capacity_notify: Arc<tokio::sync::Notify>,
    /// Max time a send may park waiting for budget headroom before yielding
    /// E_BACKPRESSURE_TIMEOUT (reliable-stream backpressure bound).
    pub backpressure_timeout_ms: u64,
    /// Which half of the session and global caps this budget draws on.
    pub direction: BudgetDirection,
    /// A client session's log, told when a wait on this budget times out.
    pub(crate) client_log: Option<Arc<crate::client_log::ClientLog>>,
}

/// The direction a stream budget accounts for.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum BudgetDirection {
    /// Bytes received from the peer and queued for JavaScript.
    Receive,
    /// Bytes written by JavaScript and queued for the transport.
    Send,
}

/// Configuration retained by an accepted stream before JS consumes it.
///
/// Accepted server streams can be created and released without ever starting
/// a read/write bridge. Keep only the shared metrics and scalar limits in that
/// deferred state; the per-stream counter and notifier are allocated when the
/// first bridge actually starts.
/// A receive half's byte budget: none, a retained config not yet turned into
/// counters, or the budget in force.
pub enum BudgetSlot {
    None,
    Deferred(DeferredStreamBudgetConfig),
    Installed(StreamBudget),
}

impl BudgetSlot {
    pub(crate) fn installed(&self) -> Option<&StreamBudget> {
        match self {
            Self::Installed(budget) => Some(budget),
            Self::None | Self::Deferred(_) => None,
        }
    }
}

#[derive(Clone)]
pub struct DeferredStreamBudgetConfig {
    server_metrics: Arc<crate::server_metrics::ServerMetrics>,
    session_metrics: Arc<crate::session_registry::SessionMetrics>,
    max_global: u64,
    max_session: u64,
    max_stream: u64,
    backpressure_timeout_ms: u64,
}

impl DeferredStreamBudgetConfig {
    pub fn new(
        server_metrics: Arc<crate::server_metrics::ServerMetrics>,
        session_metrics: Arc<crate::session_registry::SessionMetrics>,
        max_global: u64,
        max_session: u64,
        max_stream: u64,
        backpressure_timeout_ms: u64,
    ) -> Self {
        Self {
            server_metrics,
            session_metrics,
            max_global,
            max_session,
            max_stream,
            backpressure_timeout_ms,
        }
    }

    pub(super) fn session(&self) -> &Arc<crate::session_registry::SessionMetrics> {
        &self.session_metrics
    }

    pub(super) fn materialize(self) -> StreamBudget {
        StreamBudget {
            server_metrics: self.server_metrics,
            session_metrics: self.session_metrics,
            stream_queued: Arc::new(AtomicU64::new(0)),
            max_global: self.max_global,
            max_session: self.max_session,
            max_stream: self.max_stream,
            capacity_notify: StreamBudget::new_notify(),
            direction: BudgetDirection::Receive,
            backpressure_timeout_ms: self.backpressure_timeout_ms,
            client_log: None,
        }
    }
}

impl StreamBudget {
    pub(super) fn note_backpressure_timeout(&self) {
        if let Some(log) = &self.client_log {
            log.emit(crate::client_log::ClientLogEvent::BackpressureTimeout(
                match self.direction {
                    BudgetDirection::Send => crate::client_log::BackpressureOp::StreamWrite,
                    BudgetDirection::Receive => crate::client_log::BackpressureOp::StreamRead,
                },
            ));
        }
    }

    /// Fresh capacity notifier for a new stream budget.
    pub fn new_notify() -> Arc<tokio::sync::Notify> {
        Arc::new(tokio::sync::Notify::new())
    }

    /// Reserve `n` bytes, parking (lossless backpressure) until capacity frees
    /// or the backpressure deadline elapses. Returns true iff reserved.
    ///
    /// `capacity_notify` is per-stream, but the global/session tiers of the
    /// budget are shared across sibling streams whose releases notify their own
    /// notifier, not this one. So each wait is also capped at
    /// `BUDGET_POLL_INTERVAL` to re-check the shared tiers even when only a
    /// sibling freed capacity — the own-notify fast path still wakes
    /// immediately for the common case.
    pub async fn reserve_or_wait(&self, n: u64) -> bool {
        let deadline = tokio::time::Instant::now()
            + tokio::time::Duration::from_millis(self.backpressure_timeout_ms);
        self.reserve_or_wait_until(n, deadline).await
    }

    pub(super) async fn reserve_or_wait_until(
        &self,
        n: u64,
        deadline: tokio::time::Instant,
    ) -> bool {
        loop {
            if self.try_reserve(n) {
                return true;
            }
            let now = tokio::time::Instant::now();
            if now >= deadline {
                self.note_backpressure_timeout();
                return false;
            }
            // Register wakeup before re-checking so a release() between the
            // failed try_reserve and the await cannot be lost.
            let notified = self.capacity_notify.notified();
            tokio::pin!(notified);
            if self.try_reserve(n) {
                return true;
            }
            let wait = (deadline - now).min(BUDGET_POLL_INTERVAL);
            let _ = tokio::time::timeout(wait, notified).await;
        }
    }
}

pub(super) enum RecvReserveOutcome {
    Reserved,
    TimedOut,
    Stopped(Option<u32>),
}

/// Bounded receive-side reservation: parks until capacity frees, the
/// backpressure deadline elapses, or the JS side stops the stream.
///
/// The deadline is load-bearing for memory: an abandoned reader frees no
/// capacity, so an unbounded park left the bridge task alive forever, kept
/// the pending JS `read()` unsettled, and its napi self-reference pinned the
/// stream handle (plus its native channels and budget) across session close
/// and every GC. A reader that consumes anything within
/// `backpressure_timeout_ms` keeps the stream.
pub(super) async fn reserve_for_recv(
    budget: &StreamBudget,
    sz: u64,
    stop_rx: &mut oneshot::Receiver<u32>,
) -> RecvReserveOutcome {
    let _probe = await_probe::enter(&await_probe::BRIDGE_BUDGET_WAIT);
    tokio::select! {
        reserved = budget.reserve_or_wait(sz) => {
            if reserved {
                RecvReserveOutcome::Reserved
            } else {
                RecvReserveOutcome::TimedOut
            }
        }
        code = stop_rx => RecvReserveOutcome::Stopped(code.ok()),
    }
}

impl StreamBudget {
    /// The largest single reservation this budget can ever grant.
    pub fn max_reservation(&self) -> u64 {
        self.max_stream
            .min(Self::half(self.max_session))
            .min(Self::half(self.max_global))
    }

    /// Each direction's share of a session or global cap.
    pub(super) fn half(cap: u64) -> u64 {
        // A positive cap always allows a single byte. Zero disables queueing.
        (cap / 2).max(u64::from(cap != 0))
    }

    pub(super) fn global_counter(&self) -> &AtomicU64 {
        match self.direction {
            BudgetDirection::Receive => &self.server_metrics.queued_bytes_global,
            BudgetDirection::Send => &self.server_metrics.queued_bytes_global_send,
        }
    }

    pub(super) fn session_counter(&self) -> &AtomicU64 {
        match self.direction {
            BudgetDirection::Receive => &self.session_metrics.queued_bytes,
            BudgetDirection::Send => &self.session_metrics.queued_bytes_send,
        }
    }

    /// Acquire on success pairs with the Release in [`Self::release`]: a
    /// reservation granted from released bytes also sees what the releaser did
    /// before releasing them, such as marking the session ended.
    pub(super) fn try_counter(counter: &AtomicU64, n: u64, max: u64) -> bool {
        counter
            .try_update(Ordering::AcqRel, Ordering::Relaxed, |c| {
                c.checked_add(n)
                    .and_then(|next| (next <= max).then_some(next))
            })
            .is_ok()
    }

    /// A full session or stream is refused before the global budget is
    /// touched, so only a lost race rolls a charge back.
    pub fn try_reserve(&self, n: u64) -> bool {
        let global = self.global_counter();
        let session = self.session_counter();
        let session_max = Self::half(self.max_session);
        let fits = |counter: &AtomicU64, max: u64| {
            let next = counter.load(Ordering::Relaxed).checked_add(n);
            next.is_some_and(|next| next <= max)
        };
        if !fits(session, session_max) || !fits(&self.stream_queued, self.max_stream) {
            return false;
        }
        if !Self::try_counter(global, n, Self::half(self.max_global)) {
            return false;
        }
        crate::server_metrics::after_global_charge();
        if !Self::try_counter(session, n, session_max) {
            global.fetch_sub(n, Ordering::Relaxed);
            self.wake_datagram_waiters();
            return false;
        }
        if !Self::try_counter(&self.stream_queued, n, self.max_stream) {
            session.fetch_sub(n, Ordering::Relaxed);
            global.fetch_sub(n, Ordering::Relaxed);
            self.wake_datagram_waiters();
            return false;
        }
        true
    }

    /// Received stream bytes share the session and global budgets that
    /// datagram sends and receive loops wait on; sent ones have their own.
    /// Each tier wakes only the waiters it can unblock: the session's own, and
    /// the sends parked on the global budget.
    fn wake_datagram_waiters(&self) {
        if self.direction == BudgetDirection::Receive {
            self.session_metrics.capacity_notify.notify_waiters();
            self.server_metrics
                .datagram_capacity_notify
                .notify_waiters();
        }
    }

    pub fn release(&self, n: u64) {
        if self.direction == BudgetDirection::Send {
            return self.release_send(n);
        }
        self.stream_queued.fetch_sub(n, Ordering::Release);
        self.session_counter().fetch_sub(n, Ordering::Release);
        self.global_counter().fetch_sub(n, Ordering::Release);
        // Wake any recv loop parked waiting for budget headroom.
        self.capacity_notify.notify_waiters();
        self.wake_datagram_waiters();
    }
}
