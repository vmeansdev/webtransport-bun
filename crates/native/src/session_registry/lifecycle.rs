//! Session registry removal, close, drain, and owner shutdown.

use super::*;

/// Whether a session has ended, as everything attached to it sees it: the
/// datagram paths, stream accepts and every stream's write admission read the
/// same flag. It is set once by whatever learns of the end first (a local
/// close, the peer's close, the connection's loss, server shutdown, a send
/// half whose write failed because the session went) and setting it wakes
/// everyone parked on the session, so a write waiting for budget fails with
/// E_SESSION_CLOSED instead of waiting for bytes the end gives back.
#[derive(Default)]
pub struct SessionLifecycle {
    closed: Arc<AtomicBool>,
    notify: Arc<Notify>,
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

    pub(crate) fn flag(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.closed)
    }

    pub(crate) fn notifier(&self) -> Arc<Notify> {
        Arc::clone(&self.notify)
    }
}

/// Remove session from registry. Call when connection closes.
pub fn remove(session_id: &str) {
    super::closing::forget(session_id);
    mark_closed_and_notify_capacity_waiters(session_id);
    if let Some((_, state)) = REGISTRY.remove(session_id) {
        mark_state_closed_and_notify(&state);
    }
}

/// Get per-session metrics by session id. Returns None if session not found.
pub fn get_session_metrics(session_id: &str) -> Option<Arc<SessionMetrics>> {
    REGISTRY
        .get(session_id)
        .map(|entry| Arc::clone(&entry.session_metrics))
}

/// End a WebTransport session, telling the peer why.
///
/// The code and reason reach the peer as a `CLOSE_WEBTRANSPORT_SESSION` capsule
/// on the CONNECT stream — a QUIC `CONNECTION_CLOSE` carries neither. Delivery
/// is best-effort and off the caller's critical path; the connection is torn
/// down once the capsule is out. Local state is marked closed first, so pending
/// reads/writes fail immediately either way and iterators and bridge tasks
/// unblock without waiting on the wire.
pub fn close_session(session_id: &str, code: u32, reason: &str) {
    mark_closed_and_notify_capacity_waiters(session_id);
    if let Some((_, state)) = REGISTRY.remove(session_id) {
        mark_state_closed_and_notify(&state);
        state.conn.close_session(code, reason);
        super::closing::track(session_id, state.owner_server_id, state.conn.clone());
    }
}

/// Tell the peer the session is going away soon, leaving it usable.
///
/// Sends a `WT_DRAIN_SESSION` capsule. The session stays in the registry: a
/// drain is a warning, not an ending.
pub fn drain_session(session_id: &str) {
    if let Some(entry) = REGISTRY.get(session_id) {
        entry.conn.drain_session();
    }
}

/// Tell the peer not to open any further session on this connection (H3 `GOAWAY`).
///
/// `GOAWAY` is connection-scoped, not session-scoped, so this is a
/// server-initiated graceful-shutdown signal: "I'm going away, don't start new
/// sessions." The session stays in the registry and fully usable — like a drain,
/// this is a warning, not an ending. Native is single-session-per-connection, so
/// the "refuse a second session" enforcement is not exercisable through the
/// public API; the observable effect is the peer's `draining` settling.
pub fn send_goaway(session_id: &str) {
    if let Some(entry) = REGISTRY.get(session_id) {
        entry.conn.send_goaway();
    }
}

/// Tear a session down at the QUIC level without a close capsule.
///
/// For teardowns that are not an application close — a contained panic, an
/// internal invariant failure — where the peer only needs the connection gone.
pub fn abort_session(session_id: &str, code: u32, reason: &[u8]) {
    mark_closed_and_notify_capacity_waiters(session_id);
    if let Some((_, state)) = REGISTRY.remove(session_id) {
        mark_state_closed_and_notify(&state);
        state.conn.close(wtransport::VarInt::from_u32(code), reason);
    }
}

/// Close all sessions. Called during server shutdown for deterministic cleanup.
pub fn close_all(code: u32, reason: &[u8]) {
    let keys: Vec<String> = REGISTRY.iter().map(|e| e.key().clone()).collect();
    for key in keys {
        mark_closed_and_notify_capacity_waiters(&key);
        if let Some((_, state)) = REGISTRY.remove(&key) {
            mark_state_closed_and_notify(&state);
            state.conn.close(wtransport::VarInt::from_u32(code), reason);
        }
    }
}

/// Close all sessions owned by a specific server instance.
///
/// A session the application already closed is no longer registered, so its
/// own close stays the one on the wire.
pub fn close_all_for_owner(owner_server_id: u64, code: u32, reason: &[u8]) {
    let keys: Vec<String> = REGISTRY
        .iter()
        .filter(|entry| entry.value().owner_server_id == owner_server_id)
        .map(|entry| entry.key().clone())
        .collect();
    for key in keys {
        reap_session(&key, code, reason);
    }
}

/// Close one session for server shutdown, at the QUIC level.
pub fn reap_session(session_id: &str, code: u32, reason: &[u8]) {
    mark_closed_and_notify_capacity_waiters(session_id);
    if let Some((_, state)) = REGISTRY.remove(session_id) {
        mark_state_closed_and_notify(&state);
        // Counted here, not at teardown: a locally closed connection
        // reports no application code, so this is the only place that
        // knows the session was reaped rather than lost.
        state.metrics.record_session_reaped();
        state.conn.close(wtransport::VarInt::from_u32(code), reason);
    }
}

fn mark_closed_and_notify_capacity_waiters(session_id: &str) {
    if let Some(entry) = REGISTRY.get(session_id) {
        mark_state_closed_and_notify(&entry);
    }
}

fn mark_state_closed_and_notify(state: &SessionState) {
    // Also sets `datagram_lifecycle_closed` and wakes datagram readers: they
    // share the lifecycle's flag and notifier.
    state.session_metrics.lifecycle.close();
    state.stream_capacity_notify.notify_waiters();
    state.datagram_capacity_notify.notify_waiters();
    state.metrics.datagram_capacity_notify.notify_waiters();
    state.bidi_discard.wake();
    state.uni_discard.wake();
}
