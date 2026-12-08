//! WebTransport session capsules (draft-ietf-webtrans-http3 §6, RFC 9297).
//!
//! On an established CONNECT stream the WebTransport session is controlled by a
//! sequence of capsules carried as the payload of HTTP/3 DATA frames. Each
//! capsule is `Type (varint) + Length (varint) + Value`. We implement the two
//! session-lifecycle capsules:
//!
//! * `WT_CLOSE_SESSION` (0x2843): `Application Error Code (u32, big-endian)` +
//!   `Reason (UTF-8, <= 1024 bytes)`.
//! * `WT_DRAIN_SESSION` (0x78ae): empty payload.
//!
//! Parsing is bounded and panic-free: a capsule split across multiple DATA
//! frames (or multiple QUIC reads) is accumulated in [`CapsuleAssembler`] up to
//! a hard cap, and any protocol violation is surfaced as an error rather than a
//! panic. This mirrors the native wtransport fork's capsule wire format so
//! wasm<->native session close/drain interoperate.

use crate::varint;

/// `WT_CLOSE_SESSION` capsule type.
pub const CAPSULE_CLOSE_WT_SESSION: u64 = 0x2843;
/// `WT_DRAIN_SESSION` capsule type.
pub const CAPSULE_DRAIN_WT_SESSION: u64 = 0x78ae;

/// `WT_MAX_DATA` capsule type (session data limit, cumulative stream body bytes).
pub const CAPSULE_WT_MAX_DATA: u64 = 0x190B_4D3D;
/// `WT_MAX_STREAM_DATA` capsule type. Per-stream credit is not part of session
/// flow control; it is recognized only so it can be told apart from unknown ones.
pub const CAPSULE_WT_MAX_STREAM_DATA: u64 = 0x190B_4D3E;
/// `WT_MAX_STREAMS` capsule type for bidirectional streams.
pub const CAPSULE_WT_MAX_STREAMS_BIDI: u64 = 0x190B_4D3F;
/// `WT_MAX_STREAMS` capsule type for unidirectional streams.
pub const CAPSULE_WT_MAX_STREAMS_UNI: u64 = 0x190B_4D40;
/// `WT_DATA_BLOCKED` capsule type.
pub const CAPSULE_WT_DATA_BLOCKED: u64 = 0x190B_4D41;
/// `WT_STREAM_DATA_BLOCKED` capsule type (per-stream, see `WT_MAX_STREAM_DATA`).
pub const CAPSULE_WT_STREAM_DATA_BLOCKED: u64 = 0x190B_4D42;
/// `WT_STREAMS_BLOCKED` capsule type for bidirectional streams.
pub const CAPSULE_WT_STREAMS_BLOCKED_BIDI: u64 = 0x190B_4D43;
/// `WT_STREAMS_BLOCKED` capsule type for unidirectional streams.
pub const CAPSULE_WT_STREAMS_BLOCKED_UNI: u64 = 0x190B_4D44;

/// Maximum length, in bytes, of a session-close reason (§6).
pub const MAX_REASON_LEN: usize = 1024;

/// HTTP/3 DATA frame type (RFC 9114 §7.2.1); the carrier for capsules.
const H3_DATA_FRAME: u64 = 0x00;

/// Hard cap on a single accumulated capsule. The only capsules we parse have a
/// value of at most `4 + MAX_REASON_LEN`; anything claiming more is rejected
/// long before it can grow the buffer without bound.
const MAX_CAPSULE_VALUE_LEN: u64 = (4 + MAX_REASON_LEN) as u64;

/// Most capsules (recognized or skipped) handled per [`CapsuleAssembler::push`].
/// A legitimate peer sends a close or drain, perhaps with a GREASE capsule or
/// two; a DATA frame can carry up to 1 MiB, i.e. half a million empty capsules,
/// so this bounds the work one frame can cost the single-threaded engine while
/// leaving three orders of magnitude of headroom for unknown capsules.
pub const MAX_CAPSULES_PER_PUSH: usize = 1024;

/// A parsed session-lifecycle capsule.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Capsule {
    /// `WT_CLOSE_SESSION`: application error code + reason.
    Close { code: u32, reason: String },
    /// `WT_DRAIN_SESSION`.
    Drain,
    /// A session-level flow-control capsule. `value` is `Some` only when the
    /// capsule value is exactly one varint; otherwise it is malformed and the
    /// endpoint decides what that means (the parser never judges flow control).
    Flow {
        kind: FlowCapsule,
        value: Option<u64>,
    },
    /// `WT_MAX_STREAM_DATA` or `WT_STREAM_DATA_BLOCKED`; the value is ignored.
    PerStreamFlow,
}

/// The session-level flow-control capsules, each carrying one varint.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FlowCapsule {
    MaxData,
    MaxStreamsBidi,
    MaxStreamsUni,
    DataBlocked,
    StreamsBlockedBidi,
    StreamsBlockedUni,
}

impl FlowCapsule {
    const fn type_code(self) -> u64 {
        match self {
            Self::MaxData => CAPSULE_WT_MAX_DATA,
            Self::MaxStreamsBidi => CAPSULE_WT_MAX_STREAMS_BIDI,
            Self::MaxStreamsUni => CAPSULE_WT_MAX_STREAMS_UNI,
            Self::DataBlocked => CAPSULE_WT_DATA_BLOCKED,
            Self::StreamsBlockedBidi => CAPSULE_WT_STREAMS_BLOCKED_BIDI,
            Self::StreamsBlockedUni => CAPSULE_WT_STREAMS_BLOCKED_UNI,
        }
    }
}

/// A capsule-layer protocol violation. The peer's CONNECT stream must be reset
/// with `H3_MESSAGE_ERROR` when one of these is observed (§6).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CapsuleError {
    /// A `WT_CLOSE_SESSION` value was too short (<4B) or over-long (>4+1024B).
    CloseLength,
    /// A `WT_CLOSE_SESSION` reason was not valid UTF-8.
    CloseUtf8,
    /// A capsule length exceeded the hard accumulation cap.
    TooLarge,
    /// One DATA frame carried more than [`MAX_CAPSULES_PER_PUSH`] capsules.
    TooMany,
    /// A `WT_DRAIN_SESSION` capsule carried a payload; the draft defines none.
    DrainPayload,
}

/// Truncate `reason` to at most [`MAX_REASON_LEN`] bytes on a UTF-8 character
/// boundary (§6 requires senders truncate at a character boundary).
pub fn truncate_reason(reason: &[u8]) -> &[u8] {
    if reason.len() <= MAX_REASON_LEN {
        return reason;
    }
    let mut end = MAX_REASON_LEN;
    // Back up out of the middle of a multi-byte UTF-8 sequence (continuation
    // bytes are 0b10xxxxxx).
    while end > 0 && (reason[end] & 0xC0) == 0x80 {
        end -= 1;
    }
    &reason[..end]
}

/// Encode a `WT_CLOSE_SESSION` capsule (type + length + value) with the reason
/// truncated to a UTF-8 boundary. Returns the raw capsule bytes (not yet wrapped
/// in a DATA frame).
pub fn encode_close(code: u32, reason: &[u8]) -> Vec<u8> {
    let reason = truncate_reason(reason);
    let mut value = Vec::with_capacity(4 + reason.len());
    value.extend_from_slice(&code.to_be_bytes());
    value.extend_from_slice(reason);
    encode_capsule(CAPSULE_CLOSE_WT_SESSION, &value)
}

/// Encode a `WT_DRAIN_SESSION` capsule (empty value).
pub fn encode_drain() -> Vec<u8> {
    encode_capsule(CAPSULE_DRAIN_WT_SESSION, &[])
}

/// Wrap raw capsule bytes in the HTTP/3 DATA frame that carries them on the
/// CONNECT stream, matching the native fork's `Capsule::into_frame`.
pub fn into_data_frame(capsule: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(capsule.len() + 8);
    varint::encode(H3_DATA_FRAME, &mut out);
    varint::encode(capsule.len() as u64, &mut out);
    out.extend_from_slice(capsule);
    out
}

/// Convenience: a `WT_CLOSE_SESSION` capsule wrapped in its DATA frame, ready to
/// write to the CONNECT stream.
pub fn close_data_frame(code: u32, reason: &[u8]) -> Vec<u8> {
    into_data_frame(&encode_close(code, reason))
}

/// Convenience: a `WT_DRAIN_SESSION` capsule wrapped in its DATA frame.
pub fn drain_data_frame() -> Vec<u8> {
    into_data_frame(&encode_drain())
}

/// A session flow-control capsule wrapped in its DATA frame, ready to write to
/// the CONNECT stream.
pub fn flow_capsule_data_frame(kind: FlowCapsule, value: u64) -> Vec<u8> {
    varint_capsule_data_frame(kind.type_code(), value)
}

/// A capsule whose value is one varint, wrapped in its DATA frame.
pub(crate) fn varint_capsule_data_frame(kind: u64, value: u64) -> Vec<u8> {
    let mut encoded = Vec::with_capacity(8);
    varint::encode(value, &mut encoded);
    into_data_frame(&encode_capsule(kind, &encoded))
}

fn encode_capsule(kind: u64, value: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(value.len() + 8);
    varint::encode(kind, &mut out);
    varint::encode(value.len() as u64, &mut out);
    out.extend_from_slice(value);
    out
}

mod parser;

pub use parser::{parse_capsule, CapsuleAssembler, CapsuleParse};

#[cfg(test)]
#[path = "capsule_tests.rs"]
mod tests;
