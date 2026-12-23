//! The one deadline of a connect.

use crate::error::{WtCode, WtError};
use crate::server::HandshakeDeadline;
use std::future::IntoFuture;
use tokio::time::Timeout;
use tokio::time::error::Elapsed;

/// The `handshakeTimeoutMs` budget of one connect: reading the trust store,
/// the QUIC and TLS handshake and the session request share it, so a binding
/// needs no timer of its own.
pub(crate) struct ConnectDeadline {
    budget: HandshakeDeadline,
    timeout_ms: u64,
}

impl ConnectDeadline {
    pub(crate) fn start(timeout_ms: u64) -> Self {
        Self {
            budget: HandshakeDeadline::start(timeout_ms),
            timeout_ms,
        }
    }

    /// Runs one step with what the earlier ones left. A step that runs out is
    /// dropped, and what it had opened with it. The bare timer, not an
    /// `async fn`: each of those holds its argument twice, and a connect's
    /// future is large already.
    pub(crate) fn bound<F: IntoFuture>(&self, step: F) -> Timeout<F::IntoFuture> {
        tokio::time::timeout_at(self.budget.at(), step)
    }

    pub(crate) fn expired(&self, _: Elapsed) -> WtError {
        WtError::new(
            WtCode::EHandshakeTimeout,
            format!("connect timed out after {}ms", self.timeout_ms),
        )
    }
}
