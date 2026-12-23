//! What a stream may still put on the wire once its session is over: nothing.
//!
//! The peer learns why a session ended from its close. A FIN, RESET_STREAM or
//! STOP_SENDING of a stream let go of meanwhile could overtake that close and
//! read as the application's own, so it waits until the connection is gone.

use super::*;
use crate::error::{WtCode, WtError};
use crate::session_registry::SessionMetrics;
use crate::stream_fault::{E_SESSION_CLOSED, StreamFault};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

/// How long an ended session's streams wait for its connection to close before
/// they are released anyway. A local close flushes its capsule for up to 3 s
/// and then waits up to 1 s for the peer's close.
pub(crate) const CONNECTION_GONE_WAIT: Duration = Duration::from_secs(5);

/// A stream's view of its session's end.
#[derive(Default)]
pub(super) struct SessionOver {
    session: Option<Arc<SessionMetrics>>,
    /// A read failed because the session ended, which the peer's
    /// `WT_SESSION_GONE` can say before the session's own close arrives.
    read_saw_end: AtomicBool,
    /// The release waits for the connection.
    releasing: AtomicBool,
}

impl SessionOver {
    pub(super) fn of(session: Option<&Arc<SessionMetrics>>) -> Self {
        Self {
            session: session.map(Arc::clone),
            ..Self::default()
        }
    }

    pub(super) fn note_read_failure(&self, error: &WtError) {
        if error.code == WtCode::ESessionClosed {
            self.read_saw_end.store(true, Ordering::Release);
        }
    }

    pub(super) fn is_over(&self, write: Option<&WriteState>) -> bool {
        self.read_saw_end.load(Ordering::Acquire)
            || self
                .session
                .as_ref()
                .is_some_and(|session| session.lifecycle.is_closed())
            || write.and_then(WriteState::fault) == Some(StreamFault::Code(E_SESSION_CLOSED))
    }

    /// Says why a send half that its session's end cut off is over, before the
    /// release drops its bridge: a write still in flight reports it.
    pub(super) fn note_cut_off(over: bool, finished: &AtomicBool, write: &WriteState) {
        if over && !finished.load(Ordering::Acquire) {
            write.record_fault(StreamFault::Code(E_SESSION_CLOSED));
        }
    }

    pub(super) fn is_releasing(&self) -> bool {
        self.releasing.load(Ordering::Acquire)
    }

    /// Runs `release` once nothing it lets go of can reach the wire: now,
    /// unless the session is `over` and its connection is still there.
    pub(super) fn release_when_silent(
        &self,
        over: bool,
        runtime: &BridgeRuntime,
        release: impl FnOnce() + Send + 'static,
    ) {
        let session = match &self.session {
            Some(session) if over && !session.lifecycle.connection_is_gone() => session,
            _ => return release(),
        };
        if self.releasing.swap(true, Ordering::AcqRel) {
            return;
        }
        let session = Arc::clone(session);
        runtime.get().spawn(async move {
            let gone = session.lifecycle.connection_gone();
            let _ = tokio::time::timeout(CONNECTION_GONE_WAIT, gone).await;
            release();
        });
    }
}

impl BidiStreamCore {
    pub(super) fn session_is_over(&self) -> bool {
        self.session_over.is_over(self.write_state().as_deref())
    }
}

impl BidiStream {
    /// Releases the stream's native resources: now, or once the connection is
    /// gone when the session is over.
    pub fn dispose(&self) {
        let over = self.session_is_over();
        if let Ok(write) = self.write_state_or_init() {
            SessionOver::note_cut_off(over, &self.finished, &write);
        }
        let core = self.core();
        let release = move || core.dispose_now();
        self.session_over
            .release_when_silent(over, &self.bridge_runtime, release);
    }
}

impl UniRecvStream {
    /// See [`BidiStream::dispose`].
    pub fn dispose(&self) {
        let core = self.core();
        let release = move || core.dispose_now();
        self.session_over.release_when_silent(
            self.session_over.is_over(None),
            &self.bridge_runtime,
            release,
        );
    }
}
