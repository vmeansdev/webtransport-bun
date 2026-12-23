//! How a write that stopped admitting pieces reports it: a fault the half
//! keeps, or an error for this write alone.

use crate::error::WtError;
use crate::stream_fault::{E_SESSION_CLOSED, StreamFault};

pub(super) const E_BACKPRESSURE_TIMEOUT: &str = "E_BACKPRESSURE_TIMEOUT";

/// Why a write stopped admitting pieces.
pub(super) enum WriteError {
    /// A timeout or the session's end: the half keeps it as its fault when
    /// the write was cut short after a prefix.
    Fault(StreamFault),
    /// Reported to this write only.
    Only(WtError),
}

impl WriteError {
    pub(super) const TIMEOUT: Self = Self::Fault(StreamFault::Code(E_BACKPRESSURE_TIMEOUT));
    pub(super) const SESSION_CLOSED: Self = Self::Fault(StreamFault::Code(E_SESSION_CLOSED));
}

impl From<WtError> for WriteError {
    fn from(error: WtError) -> Self {
        Self::Only(error)
    }
}
