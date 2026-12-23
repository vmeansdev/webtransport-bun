//! Session registry removal, close, drain, and owner shutdown.

use super::*;

/// Whether a session has ended, as everything attached to it sees it: the
/// datagram paths, stream accepts and every stream's write admission read the
/// same flag. It is set once by whatever learns of the end first (a local
/// close, the peer's close, the connection's loss, server shutdown, a send
/// half whose write failed because the session went) and setting it wakes
/// everyone parked on the session, so a write waiting for budget fails with
/// E_SESSION_CLOSED instead of waiting for bytes the end gives back.
pub struct SessionLifecycle {
    closed: Arc<AtomicBool>,
    notify: Arc<Notify>,
    /// Set after `closed`, once the session's QUIC connection has closed.
    connection_gone: tokio::sync::watch::Sender<bool>,
    /// How the session closed; the first to know says it.
    closed_with: tokio::sync::watch::Sender<Option<ClosedWith>>,
}

/// The code and reason a session closed with. Neither for a connection lost
/// without one.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ClosedWith {
    pub code: Option<u32>,
    pub reason: Option<String>,
}

impl Default for SessionLifecycle {
    fn default() -> Self {
        Self {
            closed: Arc::default(),
            notify: Arc::default(),
            connection_gone: tokio::sync::watch::channel(false).0,
            closed_with: tokio::sync::watch::channel(None).0,
        }
    }
}

impl SessionLifecycle {
    pub fn is_closed(&self) -> bool {
        self.closed.load(Ordering::Acquire)
    }

    pub fn close(&self) {
        self.closed.store(true, Ordering::Release);
        self.notify.notify_waiters();
    }

    /// Resolves on the next [`Self::close`]; like any `Notified`, it counts
    /// from its creation, so create it before checking [`Self::is_closed`].
    pub fn closing(&self) -> tokio::sync::futures::Notified<'_> {
        self.notify.notified()
    }

    /// The session's connection has closed, or its end stopped waiting for
    /// that: nothing a stream lets go of reaches the wire any more.
    pub(crate) fn mark_connection_gone(&self) {
        self.connection_gone.send_replace(true);
    }

    pub(crate) fn note_closed_with(&self, closed: ClosedWith) {
        self.closed_with.send_if_modified(|known| {
            let first = known.is_none();
            if first {
                *known = Some(closed);
            }
            first
        });
    }

    /// Resolves once the session has closed.
    pub(crate) async fn closed_with(&self) -> ClosedWith {
        let mut known = self.closed_with.subscribe();
        let closed = known.wait_for(Option::is_some).await;
        closed
            .map(|known| known.clone())
            .ok()
            .flatten()
            .unwrap_or_default()
    }

    pub(crate) fn connection_is_gone(&self) -> bool {
        *self.connection_gone.borrow()
    }

    pub(crate) async fn connection_gone(&self) {
        let _ = self
            .connection_gone
            .subscribe()
            .wait_for(|gone| *gone)
            .await;
    }

    pub(crate) fn flag(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.closed)
    }

    pub(crate) fn notifier(&self) -> Arc<Notify> {
        Arc::clone(&self.notify)
    }
}

fn mark_state_closed_and_notify(state: &SessionState) {
    // Also sets `datagram_lifecycle_closed` and wakes datagram readers: they
    // share the lifecycle's flag and notifier.
    state.session_metrics.lifecycle.close();
    state.stream_capacity_notify.notify_waiters();
    state.session_metrics.capacity_notify.notify_waiters();
    state.metrics.datagram_capacity_notify.notify_waiters();
    state.bidi_discard.wake();
    state.uni_discard.wake();
}

impl SessionRegistry {
    /// Remove session from registry. Call when connection closes.
    pub fn remove(&self, session_id: &str) {
        self.take_entry(session_id, true);
    }

    /// Get per-session metrics by session id. Returns None if session not found.
    pub fn get_session_metrics(&self, session_id: &str) -> Option<Arc<SessionMetrics>> {
        self.with_live(session_id, |_, state| Arc::clone(&state.session_metrics))
    }

    /// End a WebTransport session, telling the peer why.
    ///
    /// The code and reason reach the peer as a `CLOSE_WEBTRANSPORT_SESSION` capsule
    /// on the CONNECT stream — a QUIC `CONNECTION_CLOSE` carries neither. Delivery
    /// is best-effort and off the caller's critical path; the connection is torn
    /// down once the capsule is out. Local state is marked closed first, so pending
    /// reads/writes fail immediately either way and iterators and bridge tasks
    /// unblock without waiting on the wire.
    pub fn close_session(&self, session_id: &str, code: u32, reason: &str) {
        let Some(mut entry) = self.entries.get_mut(session_id) else {
            return;
        };
        if let Some(state) = entry.live.take() {
            state
                .session_metrics
                .lifecycle
                .note_closed_with(ClosedWith {
                    code: Some(code),
                    reason: Some(reason.to_owned()),
                });
            mark_state_closed_and_notify(&state);
            entry.conn.close_session(code, reason);
            // Release the shard before dropping queued streams and datagrams.
            drop(entry);
        }
    }

    /// Tell the peer the session is going away soon, leaving it usable.
    ///
    /// Sends a `WT_DRAIN_SESSION` capsule. The session stays in the registry: a
    /// drain is a warning, not an ending.
    pub fn drain_session(&self, session_id: &str) {
        self.with_live(session_id, |entry, _| entry.conn.drain_session());
    }

    /// Tell the peer not to open any further session on this connection (H3 `GOAWAY`).
    ///
    /// `GOAWAY` is connection-scoped, not session-scoped, so this is a
    /// server-initiated graceful-shutdown signal: "I'm going away, don't start new
    /// sessions." The session stays in the registry and fully usable — like a drain,
    /// this is a warning, not an ending. Native is single-session-per-connection, so
    /// the "refuse a second session" enforcement is not exercisable through the
    /// public API; the observable effect is the peer's `draining` settling.
    pub fn send_goaway(&self, session_id: &str) {
        self.with_live(session_id, |entry, _| entry.conn.send_goaway());
    }

    /// Tear a session down at the QUIC level without a close capsule.
    ///
    /// For teardowns that are not an application close — a contained panic, an
    /// internal invariant failure — where the peer only needs the connection gone.
    pub fn abort_session(&self, session_id: &str, code: u32, reason: &[u8]) {
        if let Some(entry) = self.take_entry(session_id, true) {
            entry.conn.close(wtransport::VarInt::from_u32(code), reason);
        }
    }

    /// Close all sessions. Called during server shutdown for deterministic cleanup.
    pub fn close_all(&self, code: u32, reason: &[u8]) {
        let keys: Vec<String> = self.entries.iter().map(|e| e.key().clone()).collect();
        for key in keys {
            self.abort_session(&key, code, reason);
        }
    }

    /// Close all sessions owned by a specific server instance.
    ///
    /// Leave a connection already flushing an application close to its driver.
    pub fn close_all_for_owner(&self, owner_server_id: u64, code: u32, reason: &[u8]) {
        let keys: Vec<String> = self
            .entries
            .iter()
            .filter(|entry| entry.value().owner_server_id == owner_server_id)
            .map(|entry| entry.key().clone())
            .collect();
        for key in keys {
            self.reap_session(&key, code, reason);
        }
    }

    /// Close one session for server shutdown, at the QUIC level.
    pub fn reap_session(&self, session_id: &str, code: u32, reason: &[u8]) {
        let Some(SessionEntry {
            conn,
            live: Some(state),
            ..
        }) = self.take_entry(session_id, false)
        else {
            return;
        };
        // A locally closed transport has no application code to identify a reap.
        state.metrics.record_session_reaped();
        conn.close(wtransport::VarInt::from_u32(code), reason);
    }

    fn take_entry(&self, session_id: &str, include_closing: bool) -> Option<SessionEntry> {
        self.entries
            .remove_if(session_id, |_, entry| {
                if let Some(state) = &entry.live {
                    mark_state_closed_and_notify(state);
                    true
                } else {
                    include_closing
                }
            })
            .map(|(_, entry)| entry)
    }
}
