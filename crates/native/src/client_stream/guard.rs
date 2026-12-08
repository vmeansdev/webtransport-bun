//! Stream admission slot guard and abandoned-stream finalizer tracking.

use super::*;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use tokio::sync::Notify;

pub(super) enum StreamGuardAction {
    Client {
        metrics: Arc<crate::client::ClientMetrics>,
        bidi: bool,
    },
    Server {
        metrics: Arc<crate::server_metrics::ServerMetrics>,
        session: Arc<crate::session_registry::SessionMetrics>,
        bidi: bool,
        capacity_notify: Option<Arc<Notify>>,
    },
}

/// Holds the accounting action that runs when a bridge-owned stream is dropped.
pub struct StreamGuard {
    action: Option<StreamGuardAction>,
    /// Set when the handle that owns this guard is finalised by the garbage
    /// collector with the stream still open; see [`StreamGuard::mark_abandoned`].
    abandoned: bool,
    /// The same mark for a guard that has moved into a bridge task, where the
    /// handle can no longer reach it. Allocated only when a bridge starts.
    abandoned_watch: Option<Arc<AtomicBool>>,
}

impl StreamGuard {
    /// Releases a slot taken by `ClientMetrics::try_admit_stream`.
    pub fn client(metrics: Arc<crate::client::ClientMetrics>, bidi: bool) -> Self {
        Self {
            action: Some(StreamGuardAction::Client { metrics, bidi }),
            abandoned: false,
            abandoned_watch: None,
        }
    }

    pub fn server(
        metrics: Arc<crate::server_metrics::ServerMetrics>,
        session: Arc<crate::session_registry::SessionMetrics>,
        bidi: bool,
        capacity_notify: Option<Arc<Notify>>,
    ) -> Self {
        Self {
            action: Some(StreamGuardAction::Server {
                metrics,
                session,
                bidi,
                capacity_notify,
            }),
            abandoned: false,
            abandoned_watch: None,
        }
    }

    /// Records that the slot is being given back by garbage collection: the
    /// application dropped the stream without reading it to the end, stopping
    /// it or destroying it. Counted in `streamsAbandoned` when the guard drops.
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
        let Some(action) = self.action.take() else {
            return;
        };
        let abandoned = self.abandoned
            || self
                .abandoned_watch
                .as_ref()
                .is_some_and(|watch| watch.load(Ordering::Acquire));
        match action {
            StreamGuardAction::Client { metrics, bidi } => {
                metrics.streams_active.fetch_sub(1, Ordering::Relaxed);
                if abandoned {
                    metrics.streams_abandoned.fetch_add(1, Ordering::Relaxed);
                }
                let counter = if bidi {
                    &metrics.streams_bidi_active
                } else {
                    &metrics.streams_uni_active
                };
                counter.fetch_sub(1, Ordering::AcqRel);
            }
            StreamGuardAction::Server {
                metrics,
                session,
                bidi,
                capacity_notify,
            } => {
                metrics.streams_active.fetch_sub(1, Ordering::Relaxed);
                let counter = if bidi {
                    &session.streams_bidi_active
                } else {
                    &session.streams_uni_active
                };
                counter.fetch_sub(1, Ordering::Relaxed);
                if abandoned {
                    metrics.record_stream_abandoned();
                    session.streams_abandoned.fetch_add(1, Ordering::Relaxed);
                }
                if let Some(notify) = capacity_notify {
                    notify.notify_waiters();
                }
            }
        }
    }
}
