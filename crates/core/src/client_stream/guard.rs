//! Stream admission slot guard and abandoned-stream finalizer tracking.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use tokio::sync::Notify;

/// Which of a session's two stream caps a stream counts against.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StreamKind {
    Bidi,
    Uni,
}

impl StreamKind {
    /// The name diagnostics use.
    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::Bidi => "bidi",
            Self::Uni => "uni",
        }
    }
}

pub(super) enum StreamGuardAction {
    Client {
        metrics: Arc<crate::client::ClientMetrics>,
        kind: StreamKind,
    },
    Server {
        metrics: Arc<crate::server_metrics::ServerMetrics>,
        session: Arc<crate::session_registry::SessionMetrics>,
        kind: StreamKind,
        capacity_notify: Option<Arc<Notify>>,
    },
}

/// Refuses a peer-opened bidirectional stream: resets our half and stops the
/// peer's, both with WebTransport application code 0. Dropping the receive
/// half instead would make quinn send STOP_SENDING with raw code 0, outside
/// the WebTransport range.
pub(crate) fn refuse_peer_bidi((mut send, recv): (wtransport::SendStream, wtransport::RecvStream)) {
    let _ = send.reset(0);
    recv.stop(0);
}

/// Begin opening a stream only if the peer's QUIC stream credit allows it
/// now; otherwise refuse with `E_LIMIT_EXCEEDED` instead of waiting (W3C: an
/// open without `waitUntilAvailable` rejects when no stream is available, and
/// a waiting open is bounded by its caller). The first await of wtransport's
/// `open_bi`/`open_uni` is quinn's credit check, which decides on its first
/// poll and is cancel-safe, so a refused attempt opens nothing.
pub(crate) fn open_with_credit<T>(
    open: impl std::future::Future<Output = std::result::Result<T, wtransport::error::ConnectionError>>,
) -> std::result::Result<T, crate::error::WtError> {
    use std::task::{Context, Poll, Waker};
    let mut open = std::pin::pin!(open);
    match open.as_mut().poll(&mut Context::from_waker(Waker::noop())) {
        Poll::Ready(Ok(opening)) => Ok(opening),
        Poll::Ready(Err(e)) => Err(crate::error::connection_error(&e)),
        Poll::Pending => Err(crate::error::peer_stream_credit_error()),
    }
}

/// The stream slot itself: released once, when the last [`StreamGuard`]
/// sharing it drops.
struct SlotRelease {
    action: StreamGuardAction,
    abandoned: AtomicBool,
}

/// One holder of a stream slot. A unidirectional stream has one; a
/// bidirectional stream has one per half ([`StreamGuard::share`]), so the
/// slot comes back only when both halves are done.
pub struct StreamGuard {
    slot: Arc<SlotRelease>,
    /// Set when the handle that owns this guard is finalised by the garbage
    /// collector with this half still open; see [`StreamGuard::mark_abandoned`].
    abandoned: bool,
    /// The same mark for a guard that has moved into a bridge task, where the
    /// handle can no longer reach it. Allocated only when a bridge starts.
    abandoned_watch: Option<Arc<AtomicBool>>,
}

impl StreamGuard {
    fn new(action: StreamGuardAction) -> Self {
        Self {
            slot: Arc::new(SlotRelease {
                action,
                abandoned: AtomicBool::new(false),
            }),
            abandoned: false,
            abandoned_watch: None,
        }
    }

    /// Releases a slot taken by `ClientMetrics::try_admit_stream`.
    pub fn client(metrics: Arc<crate::client::ClientMetrics>, kind: StreamKind) -> Self {
        Self::new(StreamGuardAction::Client { metrics, kind })
    }

    pub fn server(
        metrics: Arc<crate::server_metrics::ServerMetrics>,
        session: Arc<crate::session_registry::SessionMetrics>,
        kind: StreamKind,
        capacity_notify: Option<Arc<Notify>>,
    ) -> Self {
        Self::new(StreamGuardAction::Server {
            metrics,
            session,
            kind,
            capacity_notify,
        })
    }

    /// A second holder of the same slot, for the other half of a
    /// bidirectional stream. Its abandoned mark is its own.
    pub fn share(&self) -> Self {
        Self {
            slot: Arc::clone(&self.slot),
            abandoned: false,
            abandoned_watch: None,
        }
    }

    /// Records that the slot is being given back by garbage collection: the
    /// application dropped the stream with this half still open. Counted in
    /// `streamsAbandoned` when the slot is released.
    pub fn mark_abandoned(&mut self) {
        self.abandoned = true;
    }

    /// A flag the owning handle keeps once the guard moves into a bridge task;
    /// setting it has the effect of [`StreamGuard::mark_abandoned`].
    pub fn abandoned_watch(&mut self) -> Arc<AtomicBool> {
        Arc::clone(
            self.abandoned_watch
                .get_or_insert_with(|| Arc::new(AtomicBool::new(false))),
        )
    }
}

impl Drop for StreamGuard {
    fn drop(&mut self) {
        let abandoned = self.abandoned
            || self
                .abandoned_watch
                .as_ref()
                .is_some_and(|watch| watch.load(Ordering::Acquire));
        if abandoned {
            self.slot.abandoned.store(true, Ordering::Release);
        }
    }
}

impl Drop for SlotRelease {
    fn drop(&mut self) {
        let abandoned = self.abandoned.load(Ordering::Acquire);
        match &self.action {
            StreamGuardAction::Client { metrics, kind } => {
                metrics.streams_active.fetch_sub(1, Ordering::Relaxed);
                if abandoned {
                    metrics.record_stream_abandoned();
                }
                let counter = match kind {
                    StreamKind::Bidi => &metrics.streams_bidi_active,
                    StreamKind::Uni => &metrics.streams_uni_active,
                };
                counter.fetch_sub(1, Ordering::AcqRel);
                metrics.slot_freed.send_replace(());
            }
            StreamGuardAction::Server {
                metrics,
                session,
                kind,
                capacity_notify,
            } => {
                metrics.streams_active.fetch_sub(1, Ordering::Relaxed);
                let counter = match kind {
                    StreamKind::Bidi => &session.streams_bidi_active,
                    StreamKind::Uni => &session.streams_uni_active,
                };
                counter.fetch_sub(1, Ordering::Relaxed);
                if abandoned {
                    metrics.record_stream_abandoned();
                    session.streams_abandoned.fetch_add(1, Ordering::Relaxed);
                }
                metrics.stream_capacity_notify.notify_waiters();
                if let Some(notify) = capacity_notify {
                    notify.notify_waiters();
                }
            }
        }
    }
}
