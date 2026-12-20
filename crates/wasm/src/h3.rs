//! Minimal HTTP/3 + WebTransport framing with bounded dynamic QPACK.
//!
//! Wire constants per RFC 9114 (HTTP/3), RFC 9204 (QPACK), RFC 9297 (datagrams),
//! and draft-ietf-webtrans-http3.
//!
//! Dynamic QPACK support is foundational (Phase 2): a capped dynamic table,
//! encoder-stream inserts, and indexed dynamic field-line decode. Full claim
//! pass still needs broader encoder strategies, decoder-stream acks, and interop
//! evidence — see remaining gaps in module tests / `docs/WASM_PROTOCOL_SCOPE.md`.

use std::borrow::Cow;
use std::collections::VecDeque;

use crate::varint;

/// A decoded header name/value pair. Static-table hits borrow the table's
/// `&'static str`s; dynamic-table and literal fields own their bytes.
pub type HeaderField = (Cow<'static, str>, Cow<'static, str>);

pub mod stream_type {
    pub const CONTROL: u64 = 0x00;
    pub const QPACK_ENCODER: u64 = 0x02;
    pub const QPACK_DECODER: u64 = 0x03;
    pub const WT_UNI: u64 = 0x54;
}
pub mod frame {
    pub const DATA: u64 = 0x00;
    pub const HEADERS: u64 = 0x01;
    pub const SETTINGS: u64 = 0x04;
    pub const WT_BIDI: u64 = 0x41;
}
pub mod setting {
    pub const QPACK_MAX_TABLE_CAPACITY: u64 = 0x01;
    pub const MAX_FIELD_SECTION_SIZE: u64 = 0x06;
    pub const QPACK_BLOCKED_STREAMS: u64 = 0x07;
    pub const ENABLE_CONNECT_PROTOCOL: u64 = 0x08;
    pub const H3_DATAGRAM: u64 = 0x33;
    pub const ENABLE_WEBTRANSPORT: u64 = 0x2b60_3742;
    // draft-07 / Chromium SETTINGS_WEBTRANS_MAX_SESSIONS_DRAFT07. The previous
    // 0x2b60_3743 was a fabricated increment of ENABLE_WEBTRANSPORT that matched
    // no draft and no implementation, so our advertised session cap was silently
    // ignored by native and Chromium alike.
    pub const WEBTRANSPORT_MAX_SESSIONS: u64 = 0xc671_706a;
    /// Draft-13 SETTINGS_WT_MAX_SESSIONS (Safari sends it next to the draft-07 id).
    pub const WT_MAX_SESSIONS_D13: u64 = 0x14e9_cd29;
    pub const WT_INITIAL_MAX_DATA: u64 = 0x2b61;
    pub const WT_INITIAL_MAX_STREAMS_UNI: u64 = 0x2b64;
    pub const WT_INITIAL_MAX_STREAMS_BIDI: u64 = 0x2b65;
}

/// Largest decoded field section we accept, measured as RFC 9114 §4.2.2 does
/// (name + value + 32 bytes per field), and advertised as
/// SETTINGS_MAX_FIELD_SECTION_SIZE. A WebTransport CONNECT carries a handful of
/// fields (`:method`, `:protocol`, `:scheme`, `:authority`, `:path`, `origin`,
/// `wt-available-protocols`, a few browser headers) that total well under 2 KiB
/// even with a long path, so 64 KiB leaves ample room while bounding what one
/// peer-controlled section can make us allocate.
pub const MAX_FIELD_SECTION_SIZE: usize = 64 * 1024;
/// Most fields one decoded section may carry; each costs at least 32 bytes of
/// the size budget, so this also bounds the per-field bookkeeping.
pub const MAX_FIELD_COUNT: usize = 256;

/// Production-safe default dynamic-table capacity (bytes), advertised in SETTINGS.
pub const DEFAULT_QPACK_MAX_TABLE_CAPACITY: u64 = 4096;
/// Conservative default for SETTINGS_QPACK_BLOCKED_STREAMS.
pub const DEFAULT_QPACK_BLOCKED_STREAMS: u64 = 16;

/// Local QPACK SETTINGS we advertise (and bound decoder state against).
/// Set either field to `0` for literal-only / no-blocking compat.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct QpackLocalSettings {
    pub max_table_capacity: u64,
    pub max_blocked_streams: u64,
}

impl Default for QpackLocalSettings {
    fn default() -> Self {
        Self {
            max_table_capacity: DEFAULT_QPACK_MAX_TABLE_CAPACITY,
            max_blocked_streams: DEFAULT_QPACK_BLOCKED_STREAMS,
        }
    }
}

impl QpackLocalSettings {
    /// Compat mode: advertise zero capacity / blocked streams (literal-only).
    pub const fn disabled() -> Self {
        Self {
            max_table_capacity: 0,
            max_blocked_streams: 0,
        }
    }
}

/// Encode the control-stream preamble: stream type byte + a SETTINGS frame
/// advertising WebTransport + H3 datagrams + QPACK limits (defaults).
pub fn encode_control_preamble(max_sessions: u64) -> Vec<u8> {
    // Production/Chromium-facing default: advertise zero QPACK table capacity
    // until decoder-stream ACKs are complete. Opt into dynamic QPACK via
    // `encode_control_preamble_with` + non-zero `QpackLocalSettings`.
    encode_control_preamble_with(max_sessions, &QpackLocalSettings::disabled())
}

/// Encode control preamble with explicit QPACK SETTINGS (use
/// [`QpackLocalSettings::disabled`] for zero-capacity compat).
pub fn encode_control_preamble_with(max_sessions: u64, qpack: &QpackLocalSettings) -> Vec<u8> {
    let mut payload = Vec::new();
    let pairs = [
        (setting::QPACK_MAX_TABLE_CAPACITY, qpack.max_table_capacity),
        (setting::QPACK_BLOCKED_STREAMS, qpack.max_blocked_streams),
        (
            setting::MAX_FIELD_SECTION_SIZE,
            MAX_FIELD_SECTION_SIZE as u64,
        ),
        (setting::ENABLE_CONNECT_PROTOCOL, 1),
        (setting::H3_DATAGRAM, 1),
        (setting::ENABLE_WEBTRANSPORT, 1),
        (setting::WEBTRANSPORT_MAX_SESSIONS, max_sessions),
    ];
    for (id, val) in pairs {
        varint::encode(id, &mut payload);
        varint::encode(val, &mut payload);
    }
    let mut out = Vec::new();
    varint::encode(stream_type::CONTROL, &mut out);
    varint::encode(frame::SETTINGS, &mut out);
    varint::encode(payload.len() as u64, &mut out);
    out.extend_from_slice(&payload);
    out
}

/// Test-only: append `extra` (id, value) pairs to the SETTINGS frame of a
/// control preamble produced by [`encode_control_preamble_with`].
#[cfg(test)]
pub fn append_settings(preamble: Vec<u8>, extra: &[(u64, u64)]) -> Vec<u8> {
    if extra.is_empty() {
        return preamble;
    }
    let (stream_type, n0) = varint::decode(&preamble).unwrap();
    let (frame_type, n1) = varint::decode(&preamble[n0..]).unwrap();
    let (_, n2) = varint::decode(&preamble[n0 + n1..]).unwrap();
    let mut payload = preamble[n0 + n1 + n2..].to_vec();
    for (id, val) in extra {
        varint::encode(*id, &mut payload);
        varint::encode(*val, &mut payload);
    }
    let mut out = Vec::new();
    varint::encode(stream_type, &mut out);
    varint::encode(frame_type, &mut out);
    varint::encode(payload.len() as u64, &mut out);
    out.extend_from_slice(&payload);
    out
}

/// Test-only: [`encode_control_preamble_with`] with `extra` pairs appended.
#[cfg(test)]
pub fn encode_control_preamble_with_extra(
    max_sessions: u64,
    qpack: &QpackLocalSettings,
    extra: &[(u64, u64)],
) -> Vec<u8> {
    append_settings(encode_control_preamble_with(max_sessions, qpack), extra)
}

#[derive(Default, Debug, PartialEq, Eq)]
pub struct PeerSettings {
    pub webtransport: bool,
    pub h3_datagram: bool,
    pub connect_protocol: bool,
    pub max_sessions: u64,
    /// Peer's draft-13 SETTINGS_WT_MAX_SESSIONS (0 if absent).
    pub max_sessions_d13: u64,
    /// Peer's SETTINGS_WT_INITIAL_MAX_STREAMS_UNI (0 if absent).
    pub wt_initial_max_streams_uni: u64,
    /// Peer's SETTINGS_WT_INITIAL_MAX_STREAMS_BIDI (0 if absent).
    pub wt_initial_max_streams_bidi: u64,
    /// Peer's SETTINGS_WT_INITIAL_MAX_DATA (0 if absent).
    pub wt_initial_max_data: u64,
    /// Peer's SETTINGS_QPACK_MAX_TABLE_CAPACITY (0 if absent).
    pub qpack_max_table_capacity: u64,
    /// Peer's SETTINGS_QPACK_BLOCKED_STREAMS (0 if absent).
    pub qpack_blocked_streams: u64,
}

impl PeerSettings {
    /// The session limit the peer announced on either max-sessions codepoint.
    pub fn max_sessions_any(&self) -> u64 {
        self.max_sessions.max(self.max_sessions_d13)
    }
}

/// Parse a SETTINGS frame payload (after type+length already stripped).
pub fn parse_settings(mut payload: &[u8]) -> Option<PeerSettings> {
    let mut s = PeerSettings::default();
    while !payload.is_empty() {
        let (id, n1) = varint::decode(payload)?;
        payload = &payload[n1..];
        let (val, n2) = varint::decode(payload)?;
        payload = &payload[n2..];
        match id {
            setting::ENABLE_WEBTRANSPORT => s.webtransport = val == 1,
            setting::H3_DATAGRAM => s.h3_datagram = val == 1,
            setting::ENABLE_CONNECT_PROTOCOL => s.connect_protocol = val == 1,
            setting::WEBTRANSPORT_MAX_SESSIONS => s.max_sessions = val,
            setting::WT_MAX_SESSIONS_D13 => s.max_sessions_d13 = val,
            setting::WT_INITIAL_MAX_STREAMS_UNI => s.wt_initial_max_streams_uni = val,
            setting::WT_INITIAL_MAX_STREAMS_BIDI => s.wt_initial_max_streams_bidi = val,
            setting::WT_INITIAL_MAX_DATA => s.wt_initial_max_data = val,
            setting::QPACK_MAX_TABLE_CAPACITY => s.qpack_max_table_capacity = val,
            setting::QPACK_BLOCKED_STREAMS => s.qpack_blocked_streams = val,
            _ => {}
        }
    }
    Some(s)
}

/// QPACK decode / encoder-stream errors.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QpackError {
    /// Field section references inserts not yet received (may unblock later).
    Blocked,
    /// Malformed encoding, OOB index, capacity abuse, or hard protocol violation.
    Invalid,
    /// The decoded section exceeds [`MAX_FIELD_SECTION_SIZE`] or [`MAX_FIELD_COUNT`].
    TooLarge,
}

/// Bytes `wrap_datagram` prepends for this session — the quarter-session-id
/// varint.
pub fn datagram_prefix_len(connect_stream_id: u64) -> usize {
    varint::width(connect_stream_id / 4)
}

/// Prepend the quarter-session-id to an application datagram payload.
pub fn wrap_datagram(connect_stream_id: u64, payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(datagram_prefix_len(connect_stream_id) + payload.len());
    varint::encode(connect_stream_id / 4, &mut out);
    out.extend_from_slice(payload);
    out
}

/// Split a received WebTransport datagram into (quarter_session_id, payload).
pub fn unwrap_datagram(buf: &[u8]) -> Option<(u64, &[u8])> {
    let (qsid, n) = varint::decode(buf)?;
    Some((qsid, &buf[n..]))
}

mod decode_headers;
mod dynamic_table;
mod encode_headers;
mod encoder;
mod qpack_streams;
mod static_table;

#[cfg(test)]
use decode_headers::{HUFFMAN_DECODES, decode_field_section_into, qpack_int_decode};
pub use decode_headers::{decode_field_section, decode_literal_headers};
use decode_headers::{decode_qpack_bytes, qpack_int_parse, qpack_string_span};
pub use dynamic_table::{DynamicTable, QpackDecoder};
pub(crate) use encode_headers::encode_field_section_prefix;
pub use encode_headers::{
    EncodedHeaders, encode_connect_request, encode_connect_request_with,
    encode_connect_response_ok, encode_connect_response_ok_with, encode_get_request,
    encode_status_response, encode_status_response_with, frame_wrap,
};
use encode_headers::{decode_required_insert_count, qpack_int};
#[cfg(test)]
use encode_headers::{encode_required_insert_count, qpack_literal};
pub use encoder::QpackEncoder;
pub use qpack_streams::{
    DecoderInstruction, encode_insert_count_increment, encode_section_acknowledgement,
    encode_stream_cancellation, feed_decoder_stream, feed_encoder_stream,
};
use static_table::qpack_static;

#[cfg(test)]
#[path = "h3_tests.rs"]
mod tests;
