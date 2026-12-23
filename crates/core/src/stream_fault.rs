//! Why a stream half failed, in the shape JavaScript receives it.
//!
//! A peer's RESET_STREAM and STOP_SENDING carry a WebTransport application
//! error code. Stream failures used to travel as bare `&'static str` codes, so
//! the code was dropped at the first match arm and the JS layer reported
//! `streamErrorCode: null`. A [`StreamFault`] keeps it until the failure is
//! made into an error, which carries it as a field.

use crate::error::{PeerCause, WtError};
use wtransport::VarInt;
use wtransport::error::{StreamReadError, StreamWriteError};
use wtransport::proto::application_error;

const E_STREAM_RESET: &str = "E_STREAM_RESET";
const E_STOP_SENDING: &str = "E_STOP_SENDING";
pub(crate) const E_SESSION_CLOSED: &str = "E_SESSION_CLOSED";

/// `WEBTRANSPORT_SESSION_GONE` (draft-ietf-webtrans-http3 §9.5): the reset code
/// for a stream whose session ended before the application handled it. It is a
/// raw QUIC code, outside the `WT_APPLICATION_ERROR` range.
pub(crate) const WT_SESSION_GONE: u32 = 0x170d_7b68;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum StreamFault {
    /// A failure without a peer code: local aborts, budgets, session loss.
    Code(&'static str),
    /// The peer reset its sending half with this application code.
    PeerReset(u32),
    /// The peer asked this side to stop sending, with this application code.
    PeerStopped(u32),
}

impl StreamFault {
    /// A peer's RESET_STREAM. `WT_SESSION_GONE` is not an application reset but
    /// the peer saying the session ended under the stream, so it reads as the
    /// session closing, the same as a connection that dropped mid-read.
    fn peer_reset(raw: VarInt) -> Self {
        if raw == VarInt::from_u32(WT_SESSION_GONE) {
            Self::Code(E_SESSION_CLOSED)
        } else {
            Self::PeerReset(peer_app_code(raw))
        }
    }

    /// A peer's STOP_SENDING. `WT_SESSION_GONE` here is the peer dropping the
    /// stream because its session ended, so it reads as the session closing,
    /// as [`Self::peer_reset`] does for the receive half.
    pub(crate) fn peer_stopped(raw: VarInt) -> Self {
        if raw == VarInt::from_u32(WT_SESSION_GONE) {
            Self::Code(E_SESSION_CLOSED)
        } else {
            Self::PeerStopped(peer_app_code(raw))
        }
    }

    /// The failure from quinn's chunk-level reads (deferred-direct lane).
    pub(crate) fn from_quic_read(err: &wtransport::quinn::ReadError) -> Self {
        match err {
            wtransport::quinn::ReadError::Reset(code) => Self::peer_reset(wire_code(*code)),
            wtransport::quinn::ReadError::ConnectionLost(_)
            | wtransport::quinn::ReadError::ClosedStream
            | wtransport::quinn::ReadError::IllegalOrderedRead
            | wtransport::quinn::ReadError::ZeroRttRejected => Self::Code(E_SESSION_CLOSED),
        }
    }

    /// The bridge and discard readers preserve the original wire reset code.
    pub(crate) fn from_read(err: &StreamReadError) -> Self {
        match err {
            StreamReadError::Reset(code) => Self::peer_reset(*code),
            StreamReadError::NotConnected | StreamReadError::QuicProto => {
                Self::Code(E_SESSION_CLOSED)
            }
        }
    }

    /// The failure from a write or finish on the send half. A connection that
    /// closed under the write, locally or by the peer, ended the session.
    pub(crate) fn from_write(err: &StreamWriteError) -> Self {
        match err {
            StreamWriteError::Stopped(code) => Self::peer_stopped(*code),
            StreamWriteError::NotConnected => Self::Code(E_SESSION_CLOSED),
            StreamWriteError::Closed | StreamWriteError::QuicProto => Self::Code(E_STREAM_RESET),
        }
    }

    /// The stable `E_*` code.
    pub(crate) fn code(self) -> &'static str {
        match self {
            Self::Code(code) => code,
            Self::PeerReset(_) => E_STREAM_RESET,
            Self::PeerStopped(_) => E_STOP_SENDING,
        }
    }

    /// The wire message: the bare `E_CODE`, or `E_CODE: detail` for a peer
    /// code, rendered exactly as the wasm backend renders it.
    pub(crate) fn message(self) -> String {
        match self {
            Self::Code(code) => code.to_string(),
            Self::PeerReset(app) => format!("{E_STREAM_RESET}: stream reset by peer (code {app})"),
            Self::PeerStopped(app) => {
                format!("{E_STOP_SENDING}: stream stopped by peer (code {app})")
            }
        }
    }

    pub(crate) fn into_error(self) -> WtError {
        match self {
            Self::Code(code) => crate::error::from_static_code(code),
            Self::PeerReset(code) => {
                WtError::exact(self.message()).caused_by(PeerCause::Reset(code))
            }
            Self::PeerStopped(code) => {
                WtError::exact(self.message()).caused_by(PeerCause::Stopped(code))
            }
        }
    }
}

/// Why a stream drain stopped short of the end of the stream.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DiscardFault {
    Stream(StreamFault),
    /// The handle's stream slot was poisoned, so the stream could not be taken.
    DeferredLockPoisoned,
}

impl DiscardFault {
    /// The connection is gone: no more streams can arrive, so the drain ends.
    pub(crate) fn ends_session(self) -> bool {
        matches!(self, Self::Stream(fault) if fault.code() == E_SESSION_CLOSED)
    }

    /// Close and reset races are expected while a peer tears down; anything
    /// else is worth a note.
    pub(crate) fn is_expected(self) -> bool {
        self.ends_session() || matches!(self, Self::Stream(fault) if fault.code() == E_STREAM_RESET)
    }

    /// The text the stderr note carries.
    pub(crate) fn diagnostic(self) -> &'static str {
        match self {
            Self::Stream(fault) => fault.code(),
            Self::DeferredLockPoisoned => "E_INTERNAL: deferred stream lock poisoned",
        }
    }
}

impl From<StreamFault> for DiscardFault {
    fn from(fault: StreamFault) -> Self {
        Self::Stream(fault)
    }
}

/// The application code a peer sent, recovered from the HTTP/3 error space.
///
/// Browsers and both of this project's engines map codes into the
/// `WT_APPLICATION_ERROR` range. Classify reserved codes on the original
/// wire value first, since application codes can share their numbers.
/// Unmapping here makes every path agree, and is a no-op for a code that is
/// already unmapped. A code outside the range is clamped to `u32`, matching the
/// wasm engine's `unmap_wt_app_error`.
pub(crate) fn peer_app_code(raw: VarInt) -> u32 {
    application_error::unmap(raw)
        .unwrap_or_else(|| u32::try_from(raw.into_inner()).unwrap_or(u32::MAX))
}

/// A code quinn reports, as the wire `VarInt` the fault constructors take.
/// Both types are bounded by 2^62, so the fallback cannot be taken.
pub(crate) fn wire_code(code: wtransport::quinn::VarInt) -> VarInt {
    VarInt::try_from_u64(code.into_inner()).unwrap_or(VarInt::MAX)
}

#[cfg(test)]
#[path = "stream_fault_tests.rs"]
mod tests;
