//! How each load session's final close ended, as far as this client can see.
//!
//! The server's own timely count is the only delivery authority. In
//! particular `unobserved` does not mean the close was lost: the transport
//! task closes its own side as soon as the peer has answered, which can hide
//! the answer from us, and a second after an unanswered acknowledgement. Both
//! read the same here as a capsule nobody acknowledged.

use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use wtransport::error::ConnectionError;

const CLOSE_OUTCOMES_ENV: &str = "LOAD_CLOSE_OUTCOMES_DIR";
/// `H3_NO_ERROR`, with which a peer ends the connection once it has read our
/// close capsule.
const PEER_READ_CLOSE: u64 = 0x100;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CloseOutcome {
    Confirmed,
    AlreadyClosed,
    OtherPeerClose,
    Unobserved,
}

/// `ended` is `None` when the connection outlived the close timeout.
fn classify(already_closed: bool, ended: Option<&ConnectionError>) -> CloseOutcome {
    if already_closed {
        return CloseOutcome::AlreadyClosed;
    }
    match ended {
        Some(ConnectionError::ApplicationClosed(close)) => {
            if close.code().into_inner() == PEER_READ_CLOSE && close.reason().is_empty() {
                CloseOutcome::Confirmed
            } else {
                CloseOutcome::OtherPeerClose
            }
        }
        _ => CloseOutcome::Unobserved,
    }
}

#[derive(Default)]
pub(super) struct CloseOutcomes {
    dir: Option<PathBuf>,
    confirmed: AtomicU64,
    already_closed: AtomicU64,
    other_peer_close: AtomicU64,
    unobserved: AtomicU64,
}

impl CloseOutcomes {
    pub(super) fn from_env() -> Self {
        Self {
            dir: std::env::var_os(CLOSE_OUTCOMES_ENV).map(PathBuf::from),
            ..Default::default()
        }
    }

    /// Ends the session and reports whether the connection finished in time.
    ///
    /// The close travels as a capsule on the CONNECT stream, which QUIC
    /// retransmits. A bare CONNECTION_CLOSE is sent once, and thousands of
    /// sessions ending together overflow the server's receive queue.
    pub(super) async fn close(&self, conn: &wtransport::Connection) -> bool {
        let already_closed = conn.quic_connection().close_reason().is_some();
        conn.close_session(0, "load test done");
        let ended = tokio::time::timeout(super::CLOSE_TIMEOUT, conn.closed())
            .await
            .ok();
        if ended.is_none() {
            conn.close(0u32.into(), b"load test done");
        }
        self.record(classify(already_closed, ended.as_ref()));
        ended.is_some()
    }

    fn record(&self, outcome: CloseOutcome) {
        let counter = match outcome {
            CloseOutcome::Confirmed => &self.confirmed,
            CloseOutcome::AlreadyClosed => &self.already_closed,
            CloseOutcome::OtherPeerClose => &self.other_peer_close,
            CloseOutcome::Unobserved => &self.unobserved,
        };
        counter.fetch_add(1, Ordering::Relaxed);
    }

    pub(super) fn json(&self) -> String {
        format!(
            "{{\"confirmed\":{},\"alreadyClosed\":{},\"otherPeerClose\":{},\"unobserved\":{}}}",
            self.confirmed.load(Ordering::Relaxed),
            self.already_closed.load(Ordering::Relaxed),
            self.other_peer_close.load(Ordering::Relaxed),
            self.unobserved.load(Ordering::Relaxed),
        )
    }

    /// Writes this process's own file. A failure is silent here because the
    /// transcript is validated byte for byte; the reader of the directory must
    /// treat a missing or malformed file as an error.
    pub(super) fn write(&self) {
        if let Some(dir) = &self.dir {
            let file = dir.join(format!("closes-{}.json", std::process::id()));
            let _ = std::fs::write(file, self.json());
        }
    }
}

#[cfg(test)]
#[path = "close_outcome_tests.rs"]
mod tests;
