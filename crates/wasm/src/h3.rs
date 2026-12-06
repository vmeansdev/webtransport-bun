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
    encode_control_preamble_with_extra(max_sessions, qpack, &[])
}

/// Like [`encode_control_preamble_with`], appending `extra` (id, value) pairs
/// after the standard SETTINGS.
pub fn encode_control_preamble_with_extra(
    max_sessions: u64,
    qpack: &QpackLocalSettings,
    extra: &[(u64, u64)],
) -> Vec<u8> {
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
    for (id, val) in pairs.iter().chain(extra) {
        varint::encode(*id, &mut payload);
        varint::encode(*val, &mut payload);
    }
    let mut out = Vec::new();
    varint::encode(stream_type::CONTROL, &mut out);
    varint::encode(frame::SETTINGS, &mut out);
    varint::encode(payload.len() as u64, &mut out);
    out.extend_from_slice(&payload);
    out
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
    /// Every (id, value) pair in the order received, at most
    /// [`MAX_RAW_SETTINGS`].
    pub raw: Vec<(u64, u64)>,
}

impl PeerSettings {
    /// The session limit the peer announced on either max-sessions codepoint.
    pub fn max_sessions_any(&self) -> u64 {
        self.max_sessions.max(self.max_sessions_d13)
    }
}

/// Cap on [`PeerSettings::raw`] entries.
pub const MAX_RAW_SETTINGS: usize = 64;

/// Parse a SETTINGS frame payload (after type+length already stripped).
pub fn parse_settings(mut payload: &[u8]) -> Option<PeerSettings> {
    let mut s = PeerSettings::default();
    while !payload.is_empty() {
        let (id, n1) = varint::decode(payload)?;
        payload = &payload[n1..];
        let (val, n2) = varint::decode(payload)?;
        payload = &payload[n2..];
        if s.raw.len() < MAX_RAW_SETTINGS {
            s.raw.push((id, val));
        }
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

#[derive(Debug, Clone)]
struct DynEntry {
    name: String,
    value: String,
}

/// Bounded QPACK dynamic table (RFC 9204 §3.2).
#[derive(Debug, Clone)]
pub struct DynamicTable {
    /// Oldest at front, newest at back.
    entries: VecDeque<DynEntry>,
    /// Current capacity (bytes); starts at 0 until Set Capacity.
    capacity: usize,
    /// SETTINGS / local hard cap.
    max_capacity: usize,
    /// Sum of entry sizes currently in the table.
    size: usize,
    /// Total inserts ever (absolute index of newest entry when non-empty).
    insert_count: u64,
}

impl DynamicTable {
    pub fn new(max_capacity: usize) -> Self {
        Self {
            entries: VecDeque::new(),
            capacity: 0,
            max_capacity,
            size: 0,
            insert_count: 0,
        }
    }

    pub fn insert_count(&self) -> u64 {
        self.insert_count
    }

    pub fn capacity(&self) -> usize {
        self.capacity
    }

    pub fn max_capacity(&self) -> usize {
        self.max_capacity
    }

    pub fn size(&self) -> usize {
        self.size
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    fn entry_size(name: &str, value: &str) -> usize {
        name.len().saturating_add(value.len()).saturating_add(32)
    }

    /// RFC 9204 §4.3.1 — capacity must not exceed the SETTINGS max.
    pub fn set_capacity(&mut self, capacity: usize) -> Result<(), QpackError> {
        self.set_capacity_with_ack_floor(capacity, None)
    }

    /// Like [`Self::set_capacity`], but encoder tables must not evict entries
    /// newer than `ack_floor` (Known Received Count).
    pub fn set_capacity_with_ack_floor(
        &mut self,
        capacity: usize,
        ack_floor: Option<u64>,
    ) -> Result<(), QpackError> {
        if capacity > self.max_capacity {
            return Err(QpackError::Invalid);
        }
        self.capacity = capacity;
        self.evict_to_fit(0, ack_floor)
    }

    /// Insert a name/value pair, evicting oldest entries as needed.
    pub fn insert(&mut self, name: String, value: String) -> Result<(), QpackError> {
        self.insert_with_ack_floor(name, value, None)
    }

    /// Encoder insert: never evict dynamic entries with absolute index
    /// `> ack_floor` (unacknowledged). Returns [`QpackError::Invalid`] when the
    /// insert cannot fit without dropping unacked entries (RFC 9204 §3.2.2).
    pub fn insert_with_ack_floor(
        &mut self,
        name: String,
        value: String,
        ack_floor: Option<u64>,
    ) -> Result<(), QpackError> {
        let sz = Self::entry_size(&name, &value);
        if sz > self.capacity {
            // Oversized relative to current capacity: RFC 9204 treats this as an
            // encoder-stream error — do not pretend success after a no-op clear.
            return Err(QpackError::Invalid);
        }
        self.evict_to_fit(sz, ack_floor)?;
        self.entries.push_back(DynEntry { name, value });
        self.size = self.size.saturating_add(sz);
        self.insert_count = self.insert_count.saturating_add(1);
        Ok(())
    }

    fn evict_to_fit(
        &mut self,
        additional: usize,
        ack_floor: Option<u64>,
    ) -> Result<(), QpackError> {
        while !self.entries.is_empty()
            && (additional == usize::MAX || self.size.saturating_add(additional) > self.capacity)
        {
            if let Some(oldest) = self.oldest_absolute() {
                if let Some(floor) = ack_floor {
                    if oldest > floor {
                        return Err(QpackError::Invalid);
                    }
                }
            }
            if let Some(e) = self.entries.pop_front() {
                self.size = self
                    .size
                    .saturating_sub(Self::entry_size(&e.name, &e.value));
            }
            if additional == usize::MAX && self.entries.is_empty() {
                break;
            }
        }
        if additional != usize::MAX && self.size.saturating_add(additional) > self.capacity {
            return Err(QpackError::Invalid);
        }
        Ok(())
    }

    fn oldest_absolute(&self) -> Option<u64> {
        if self.entries.is_empty() {
            None
        } else {
            Some(self.insert_count - self.entries.len() as u64 + 1)
        }
    }

    /// Look up by absolute index (1-based). `None` if missing / evicted / OOB.
    pub fn get_absolute(&self, abs: u64) -> Option<(&str, &str)> {
        if abs == 0 {
            return None;
        }
        let oldest = self.oldest_absolute()?;
        if abs < oldest || abs > self.insert_count {
            return None;
        }
        let idx = (abs - oldest) as usize;
        let e = self.entries.get(idx)?;
        Some((e.name.as_str(), e.value.as_str()))
    }

    /// Relative index w.r.t. Base (RFC 9204 §3.2.5).
    ///
    /// Relative index 0 is the entry inserted just before Base. The RFC numbers
    /// absolute indexes from 0 and so writes this as `Base - rel - 1`; this table
    /// numbers them from 1, which cancels the offset, leaving `abs = Base - rel`.
    /// Post-base (`abs = Base + post + 1`) then covers exactly the entries with
    /// `abs > Base`, so relative and post-base indexing agree with no gap.
    pub fn get_relative(&self, relative: u64, base: u64) -> Option<(&str, &str)> {
        let abs = base.checked_sub(relative)?;
        self.get_absolute(abs)
    }

    /// Post-base index (RFC 9204 §3.2.6): abs = Base + post + 1.
    pub fn get_post_base(&self, post: u64, base: u64) -> Option<(&str, &str)> {
        let abs = base.checked_add(post)?.checked_add(1)?;
        self.get_absolute(abs)
    }
}

/// Decoder-side QPACK state: dynamic table + blocked-stream limit.
#[derive(Debug, Clone)]
pub struct QpackDecoder {
    table: DynamicTable,
    max_blocked_streams: u64,
    /// Inserts we have acknowledged to the peer via decoder-stream ICI.
    known_received_count: u64,
}

impl QpackDecoder {
    pub fn new(settings: &QpackLocalSettings) -> Self {
        let max_cap = usize::try_from(settings.max_table_capacity).unwrap_or(usize::MAX);
        Self {
            table: DynamicTable::new(max_cap),
            max_blocked_streams: settings.max_blocked_streams,
            known_received_count: 0,
        }
    }

    pub fn disabled() -> Self {
        Self::new(&QpackLocalSettings::disabled())
    }

    pub fn table(&self) -> &DynamicTable {
        &self.table
    }

    pub fn table_mut(&mut self) -> &mut DynamicTable {
        &mut self.table
    }

    pub fn max_blocked_streams(&self) -> u64 {
        self.max_blocked_streams
    }

    pub fn max_table_capacity(&self) -> u64 {
        self.table.max_capacity() as u64
    }

    pub fn known_received_count(&self) -> u64 {
        self.known_received_count
    }

    pub fn note_insert_count_increment(&mut self, delta: u64) {
        self.known_received_count = self.known_received_count.saturating_add(delta);
    }
}

impl Default for QpackDecoder {
    /// Matches [`encode_control_preamble`]: zero capacity until opt-in dynamic QPACK.
    fn default() -> Self {
        Self::disabled()
    }
}

/// Encoder-side dynamic table + helpers to emit encoder-stream inserts.
/// Outbound HEADERS use literals while the effective capacity is 0 (the RFC 9204
/// default, and what the endpoint uses until the peer's SETTINGS arrive).
#[derive(Debug, Clone)]
pub struct QpackEncoder {
    table: DynamicTable,
    /// Inserts the peer has acknowledged via decoder-stream ICI / section acks.
    known_received_count: u64,
    /// Our own policy ceiling for the table (the locally configured capacity).
    local_max_capacity: usize,
    /// The peer's SETTINGS_QPACK_MAX_TABLE_CAPACITY: the decoder's real maximum,
    /// from which Required Insert Count is encoded (RFC 9204 §4.5.1.1).
    peer_max_capacity: usize,
    /// The peer's SETTINGS_QPACK_BLOCKED_STREAMS.
    peer_blocked_streams: u64,
    /// Required Insert Counts of sent sections that may still be blocked at the
    /// peer's decoder (RIC above the Known Received Count when sent).
    blocking_rics: Vec<u64>,
}

impl QpackEncoder {
    /// An encoder whose peer is assumed to accept `max_capacity` and any number
    /// of blocked streams. The endpoint uses [`Self::awaiting_peer`] instead.
    pub fn new(max_capacity: usize) -> Self {
        Self {
            table: DynamicTable::new(max_capacity),
            known_received_count: 0,
            local_max_capacity: max_capacity,
            peer_max_capacity: max_capacity,
            peer_blocked_streams: u64::MAX,
            blocking_rics: Vec::new(),
        }
    }

    /// An encoder that stays literal-only until [`Self::apply_peer_settings`]
    /// has seen the peer's SETTINGS; `local_max_capacity` is our policy ceiling.
    pub fn awaiting_peer(local_max_capacity: usize) -> Self {
        Self {
            table: DynamicTable::new(0),
            known_received_count: 0,
            local_max_capacity,
            peer_max_capacity: 0,
            peer_blocked_streams: 0,
            blocking_rics: Vec::new(),
        }
    }

    /// Size the encoder from the peer's SETTINGS (RFC 9204 §3.2.3): the usable
    /// capacity is `min(local policy, peer maximum)`. Call once, before any insert.
    pub fn apply_peer_settings(&mut self, peer_capacity: u64, peer_blocked_streams: u64) {
        if self.table.insert_count() != 0 {
            return;
        }
        let peer = usize::try_from(peer_capacity).unwrap_or(usize::MAX);
        let effective = self.local_max_capacity.min(peer);
        // No entry is smaller than 32 bytes, so a smaller table cannot be used.
        self.table.max_capacity = if effective < 32 { 0 } else { effective };
        self.peer_max_capacity = peer;
        self.peer_blocked_streams = peer_blocked_streams;
    }

    pub fn disabled() -> Self {
        Self::new(0)
    }

    pub fn table(&self) -> &DynamicTable {
        &self.table
    }

    pub fn known_received_count(&self) -> u64 {
        self.known_received_count
    }

    /// Peer Insert Count Increment (RFC 9204 §4.4.3). An increment that
    /// acknowledges more inserts than were sent is a decoder stream error.
    pub fn note_peer_ici(&mut self, delta: u64) -> Result<(), QpackError> {
        let known = self
            .known_received_count
            .checked_add(delta)
            .filter(|known| *known <= self.table.insert_count())
            .ok_or(QpackError::Invalid)?;
        self.known_received_count = known;
        self.prune_blocking();
        Ok(())
    }

    /// Peer Section Acknowledgement: raise KRC to at least `ric`.
    pub fn note_section_ack(&mut self, ric: u64) {
        if ric > self.known_received_count {
            self.known_received_count = ric.min(self.table.insert_count());
        }
        self.prune_blocking();
    }

    fn prune_blocking(&mut self) {
        let krc = self.known_received_count;
        self.blocking_rics.retain(|ric| *ric > krc);
    }

    /// May one more section reference an insert the peer has not acknowledged?
    fn may_block_another_stream(&self) -> bool {
        (self.blocking_rics.len() as u64) < self.peer_blocked_streams
    }

    /// Emit a Set Dynamic Table Capacity instruction and apply it locally.
    pub fn set_capacity_instruction(&mut self, capacity: usize) -> Result<Vec<u8>, QpackError> {
        self.table
            .set_capacity_with_ack_floor(capacity, Some(self.known_received_count))?;
        let mut out = Vec::new();
        // 001 capacity (5+)
        qpack_int(0x20, 5, capacity as u64, &mut out);
        Ok(out)
    }

    /// Insert With Literal Name (QPACK analogue of HPACK "literal with
    /// incremental indexing") and return the encoder-stream bytes.
    pub fn insert_literal_instruction(
        &mut self,
        name: &str,
        value: &str,
    ) -> Result<Vec<u8>, QpackError> {
        let mut out = Vec::new();
        // 01 H(=0) name-len (5+)
        qpack_int(0x40, 5, name.len() as u64, &mut out);
        out.extend_from_slice(name.as_bytes());
        qpack_int(0x00, 7, value.len() as u64, &mut out);
        out.extend_from_slice(value.as_bytes());
        self.table.insert_with_ack_floor(
            name.to_string(),
            value.to_string(),
            Some(self.known_received_count),
        )?;
        Ok(out)
    }

    /// Absolute insert index of a dynamic entry matching name+value, if any.
    pub fn find_absolute(&self, name: &str, value: &str) -> Option<u64> {
        let count = self.table.insert_count();
        for abs in 1..=count {
            if let Some((n, v)) = self.table.get_absolute(abs) {
                if n == name && v == value {
                    return Some(abs);
                }
            }
        }
        None
    }

    /// Build a field section that references the newest dynamic entry (relative
    /// index 0) with Base = insert_count (RFC 9204 §4.5.1). Used by unit tests /
    /// optional encoder paths when capacity > 0.
    pub fn encode_indexed_newest_section(&self) -> Option<Vec<u8>> {
        let insert_count = self.table.insert_count();
        if insert_count == 0 {
            return None;
        }
        let ric = insert_count;
        let base = insert_count;
        let mut out = Vec::new();
        encode_field_section_prefix(ric, base, self.peer_max_capacity, &mut out)?;
        // Indexed Field Line, dynamic (T=0), relative index 0 → abs = Base.
        qpack_int(0x80, 6, 0, &mut out);
        Some(out)
    }

    /// Encode one Indexed Field Line for a dynamic absolute index (Base = insert_count).
    fn encode_dynamic_indexed(&self, abs: u64, base: u64, out: &mut Vec<u8>) -> Option<()> {
        // The decoder resolves abs = Base - rel (1-based table), so rel = Base - abs.
        // `checked_sub` rejects an entry newer than Base (which relative indexing
        // cannot name — that is what post-base indexing is for).
        let rel = base.checked_sub(abs)?;
        qpack_int(0x80, 6, rel, out);
        Some(())
    }
}

impl Default for QpackEncoder {
    fn default() -> Self {
        Self::disabled()
    }
}

/// Result of building an outbound HEADERS frame that may include encoder-stream inserts.
pub struct EncodedHeaders {
    pub headers_frame: Vec<u8>,
    pub encoder_stream: Vec<u8>,
    /// Required Insert Count for this section (0 when literal-only).
    pub ric: u64,
}

/// Where one field of an outgoing section comes from.
enum FieldSource {
    Dynamic(u64),
    Literal,
}

/// Encode `fields` as one HEADERS frame, indexing them into the dynamic table
/// where the peer's SETTINGS and acknowledgements allow it. `literal_frame` is
/// the plain HEADERS frame used while the table is unusable (capacity 0).
///
/// An entry the peer has not acknowledged (index above the Known Received Count)
/// is referenced, or inserted for this section, only while the peer's blocked
/// streams budget has room (RFC 9204 §2.1.2); otherwise the field goes out as a
/// literal. On `Err` the encoder is left unchanged.
fn encode_section_with(
    encoder: &mut QpackEncoder,
    fields: &[(&str, &str)],
    literal_frame: impl FnOnce() -> Vec<u8>,
) -> Result<EncodedHeaders, QpackError> {
    if encoder.table.max_capacity() == 0 {
        return Ok(EncodedHeaders {
            headers_frame: literal_frame(),
            encoder_stream: Vec::new(),
            ric: 0,
        });
    }
    // Encode against a clone so a mid-flight Err cannot leave unreplicated
    // inserts in the live encoder (literal fallback would desync the peer).
    let mut scratch = encoder.clone();
    let mut encoder_stream = Vec::new();
    if scratch.table.capacity() == 0 {
        encoder_stream.extend(scratch.set_capacity_instruction(scratch.table.max_capacity())?);
    }
    let may_block = scratch.may_block_another_stream();
    let mut sources = Vec::with_capacity(fields.len());
    for (name, value) in fields {
        let source = match scratch.find_absolute(name, value) {
            Some(abs) if abs <= scratch.known_received_count || may_block => {
                FieldSource::Dynamic(abs)
            }
            Some(_) => FieldSource::Literal,
            None if may_block => {
                encoder_stream.extend(scratch.insert_literal_instruction(name, value)?);
                FieldSource::Dynamic(scratch.table.insert_count())
            }
            None => FieldSource::Literal,
        };
        sources.push(source);
    }
    // A later insert may have evicted an entry an earlier field points at.
    let mut ric = 0;
    for source in &sources {
        if let FieldSource::Dynamic(abs) = source {
            if scratch.table.get_absolute(*abs).is_none() {
                return Err(QpackError::Invalid);
            }
            ric = ric.max(*abs);
        }
    }
    let base = if ric == 0 {
        0
    } else {
        scratch.table.insert_count()
    };
    let mut out = Vec::new();
    encode_field_section_prefix(ric, base, scratch.peer_max_capacity, &mut out)
        .ok_or(QpackError::Invalid)?;
    for ((name, value), source) in fields.iter().zip(&sources) {
        match source {
            FieldSource::Dynamic(abs) => scratch
                .encode_dynamic_indexed(*abs, base, &mut out)
                .ok_or(QpackError::Invalid)?,
            FieldSource::Literal => qpack_literal(name, value, &mut out),
        }
    }
    if ric > scratch.known_received_count {
        scratch.blocking_rics.push(ric);
    }
    *encoder = scratch;
    Ok(EncodedHeaders {
        headers_frame: frame_wrap(frame::HEADERS, &out),
        encoder_stream,
        ric,
    })
}

/// Build CONNECT request HEADERS, using the dynamic table when the peer allows.
pub fn encode_connect_request_with(
    encoder: &mut QpackEncoder,
    authority: &str,
    path: &str,
) -> Result<EncodedHeaders, QpackError> {
    encode_section_with(
        encoder,
        &[
            (":method", "CONNECT"),
            (":protocol", "webtransport"),
            (":scheme", "https"),
            (":authority", authority),
            (":path", path),
        ],
        || encode_connect_request(authority, path),
    )
}

/// Build a `:status` response, using the dynamic table when the peer allows.
pub fn encode_status_response_with(
    encoder: &mut QpackEncoder,
    status: &str,
) -> Result<EncodedHeaders, QpackError> {
    encode_section_with(encoder, &[(":status", status)], || {
        encode_status_response(status)
    })
}

pub fn encode_connect_response_ok_with(
    encoder: &mut QpackEncoder,
) -> Result<EncodedHeaders, QpackError> {
    encode_status_response_with(encoder, "200")
}

/// Encode Required Insert Count + Base prefix for a field section (RFC 9204 §4.5.1).
pub(crate) fn encode_field_section_prefix(
    ric: u64,
    base: u64,
    max_capacity: usize,
    out: &mut Vec<u8>,
) -> Option<()> {
    let encoded_ric = encode_required_insert_count(ric, max_capacity)?;
    qpack_int(0x00, 8, encoded_ric, out);
    if base >= ric {
        let delta = base - ric;
        qpack_int(0x00, 7, delta, out); // S=0
    } else {
        let delta = ric - base - 1;
        qpack_int(0x80, 7, delta, out); // S=1
    }
    Some(())
}

fn encode_required_insert_count(ric: u64, max_capacity: usize) -> Option<u64> {
    if ric == 0 {
        return Some(0);
    }
    let max_entries = (max_capacity / 32) as u64;
    if max_entries == 0 {
        return None;
    }
    Some((ric % (2 * max_entries)) + 1)
}

/// Decode an encoded Required Insert Count (RFC 9204 §4.5.1.1).
///
/// `max_capacity` is the decoder's own advertised table capacity. A result
/// above `total_inserts` is a legitimate reference to an insert that has not
/// arrived yet; the caller treats it as blocked.
fn decode_required_insert_count(
    encoded: u64,
    max_capacity: usize,
    total_inserts: u64,
) -> Result<u64, QpackError> {
    if encoded == 0 {
        return Ok(0);
    }
    let max_entries = (max_capacity / 32) as u64;
    let full_range = max_entries.checked_mul(2).ok_or(QpackError::Invalid)?;
    if encoded > full_range {
        return Err(QpackError::Invalid);
    }
    let max_value = total_inserts
        .checked_add(max_entries)
        .ok_or(QpackError::Invalid)?;
    let max_wrapped = (max_value / full_range) * full_range;
    let mut ric = max_wrapped
        .checked_add(encoded)
        .ok_or(QpackError::Invalid)?
        - 1;
    if ric > max_value {
        if ric <= full_range {
            return Err(QpackError::Invalid);
        }
        ric -= full_range;
    }
    if ric == 0 {
        return Err(QpackError::Invalid);
    }
    Ok(ric)
}

/// Upper bound on a QPACK name or value literal in an encoder-stream
/// instruction. Matches the 1 MiB cap the endpoint applies to its encoder-stream
/// receive buffer, so a longer literal can never complete and is rejected up
/// front instead of waiting for bytes that will never be buffered.
const MAX_QPACK_STRING_LEN: u64 = 1 << 20;

/// Apply complete encoder-stream instructions (RFC 9204 §4.3). Returns the
/// number of bytes consumed; trailing partial instructions are left unconsumed.
///
/// An instruction is only decoded once all of its length-prefixed parts are
/// buffered, so a partial one costs a length check per packet, not a re-decode.
/// Bytes that can never form a valid instruction (overlong integers, invalid
/// Huffman or UTF-8) are an error rather than a wait for more input.
pub fn feed_encoder_stream(decoder: &mut QpackDecoder, data: &[u8]) -> Result<usize, QpackError> {
    let mut offset = 0usize;
    while offset < data.len() {
        let Some(consumed) = apply_encoder_instruction(decoder, &data[offset..])? else {
            break;
        };
        offset = offset.checked_add(consumed).ok_or(QpackError::Invalid)?;
    }
    Ok(offset)
}

/// Apply the instruction at the start of `buf`. `Ok(None)` means more bytes
/// could still complete it.
fn apply_encoder_instruction(
    decoder: &mut QpackDecoder,
    buf: &[u8],
) -> Result<Option<usize>, QpackError> {
    let first = buf[0];
    if first & 0x80 != 0 {
        // Insert With Name Reference: 1 T index(6+) + value.
        let static_table = first & 0x40 != 0;
        let Some((idx, n)) = qpack_int_parse(buf, 6)? else {
            return Ok(None);
        };
        let name = if static_table {
            qpack_static(idx).ok_or(QpackError::Invalid)?.0.to_string()
        } else {
            let abs = decoder
                .table
                .insert_count()
                .checked_sub(idx)
                .ok_or(QpackError::Invalid)?;
            decoder
                .table
                .get_absolute(abs)
                .ok_or(QpackError::Invalid)?
                .0
                .to_string()
        };
        let Some((huffman, start, end)) = qpack_string_span(&buf[n..], MAX_QPACK_STRING_LEN)?
        else {
            return Ok(None);
        };
        let value =
            decode_qpack_bytes(&buf[n + start..n + end], huffman).ok_or(QpackError::Invalid)?;
        decoder.table.insert(name, value)?;
        Ok(Some(n + end))
    } else if first & 0x40 != 0 {
        // Insert With Literal Name: 01 H nameLen(5+) name value.
        let huffman = first & 0x20 != 0;
        let Some((nlen, n1)) = qpack_int_parse(buf, 5)? else {
            return Ok(None);
        };
        if nlen > MAX_QPACK_STRING_LEN {
            return Err(QpackError::Invalid);
        }
        let name_end = n1
            .checked_add(usize::try_from(nlen).map_err(|_| QpackError::Invalid)?)
            .ok_or(QpackError::Invalid)?;
        if buf.len() < name_end {
            return Ok(None);
        }
        let Some((value_huffman, start, end)) =
            qpack_string_span(&buf[name_end..], MAX_QPACK_STRING_LEN)?
        else {
            return Ok(None);
        };
        let name = decode_qpack_bytes(&buf[n1..name_end], huffman).ok_or(QpackError::Invalid)?;
        let value = decode_qpack_bytes(&buf[name_end + start..name_end + end], value_huffman)
            .ok_or(QpackError::Invalid)?;
        decoder.table.insert(name, value)?;
        Ok(Some(name_end + end))
    } else if first & 0x20 != 0 {
        // Set Dynamic Table Capacity: 001 capacity(5+).
        let Some((cap, n)) = qpack_int_parse(buf, 5)? else {
            return Ok(None);
        };
        let cap_us = usize::try_from(cap).map_err(|_| QpackError::Invalid)?;
        decoder.table.set_capacity(cap_us)?;
        Ok(Some(n))
    } else {
        // Duplicate: 000 index(5+).
        let Some((idx, n)) = qpack_int_parse(buf, 5)? else {
            return Ok(None);
        };
        let abs = decoder
            .table
            .insert_count()
            .checked_sub(idx)
            .ok_or(QpackError::Invalid)?;
        let (name, value) = decoder
            .table
            .get_absolute(abs)
            .ok_or(QpackError::Invalid)
            .map(|(n, v)| (n.to_string(), v.to_string()))?;
        decoder.table.insert(name, value)?;
        Ok(Some(n))
    }
}

/// Encode a Section Acknowledgement decoder instruction (RFC 9204 §4.4.1).
/// `stream_id` is the request stream id whose field section was fully processed.
pub fn encode_section_acknowledgement(stream_id: u64) -> Vec<u8> {
    let mut out = Vec::new();
    qpack_int(0x80, 7, stream_id, &mut out);
    out
}

/// Encode an Insert Count Increment decoder instruction (RFC 9204 §4.4.3).
pub fn encode_insert_count_increment(delta: u64) -> Vec<u8> {
    let mut out = Vec::new();
    qpack_int(0x00, 6, delta, &mut out);
    out
}

/// Parse peer decoder-stream instructions (acks / cancellations / ICI).
/// Returns bytes consumed, ICI delta sum, and section-ack stream ids.
pub fn feed_decoder_stream(
    data: &[u8],
) -> Result<
    (
        usize,
        u64,      /* ici delta */
        Vec<u64>, /* section ack sids */
    ),
    QpackError,
> {
    let mut offset = 0usize;
    let mut ici_total = 0u64;
    let mut section_acks = Vec::new();
    while offset < data.len() {
        let buf = &data[offset..];
        let first = buf[0];
        let consumed = if first & 0x80 != 0 {
            // Section Acknowledgement: 1 stream_id(7+)
            let Some((sid, n)) = qpack_int_parse(buf, 7)? else {
                break;
            };
            section_acks.push(sid);
            n
        } else if first & 0x40 != 0 {
            // Stream Cancellation: 01 stream_id(6+)
            let Some((_sid, n)) = qpack_int_parse(buf, 6)? else {
                break;
            };
            n
        } else {
            // Insert Count Increment: 00 delta(6+). RFC 9204 §4.4.3: a zero
            // increment is a decoder stream error.
            let Some((delta, n)) = qpack_int_parse(buf, 6)? else {
                break;
            };
            if delta == 0 {
                return Err(QpackError::Invalid);
            }
            ici_total = ici_total.checked_add(delta).ok_or(QpackError::Invalid)?;
            n
        };
        offset += consumed;
    }
    Ok((offset, ici_total, section_acks))
}

/// QPACK integer with an N-bit prefix (RFC 9204 §4.1.1 / RFC 7541 §5.1).
fn qpack_int(prefix: u8, n: u8, value: u64, out: &mut Vec<u8>) {
    let max = (1u64 << n) - 1;
    if value < max {
        out.push(prefix | value as u8);
    } else {
        out.push(prefix | max as u8);
        let mut v = value - max;
        while v >= 128 {
            out.push((v as u8 & 0x7f) | 0x80);
            v >>= 7;
        }
        out.push(v as u8);
    }
}

/// Literal Field Line With Literal Name, no Huffman (RFC 9204 §4.5.6).
fn qpack_literal(name: &str, value: &str, out: &mut Vec<u8>) {
    // 0010 N(=0) then 3-bit name-length prefix -> pattern 0x20
    qpack_int(0x20, 3, name.len() as u64, out);
    out.extend_from_slice(name.as_bytes());
    qpack_int(0x00, 7, value.len() as u64, out); // value: 1-bit Huffman flag (0) + 7-bit len
    out.extend_from_slice(value.as_bytes());
}

/// Build a HEADERS frame for the WebTransport Extended CONNECT request.
pub fn encode_connect_request(authority: &str, path: &str) -> Vec<u8> {
    let mut fields = Vec::new();
    fields.push(0x00); // Required Insert Count = 0
    fields.push(0x00); // S bit + Delta Base = 0
    qpack_literal(":method", "CONNECT", &mut fields);
    qpack_literal(":protocol", "webtransport", &mut fields);
    qpack_literal(":scheme", "https", &mut fields);
    qpack_literal(":authority", authority, &mut fields);
    qpack_literal(":path", path, &mut fields);
    frame_wrap(frame::HEADERS, &fields)
}

/// Build a plain HTTP/3 GET request HEADERS frame (no `:protocol`). Used in
/// tests to exercise the non-CONNECT request rejection path.
pub fn encode_get_request(authority: &str, path: &str) -> Vec<u8> {
    let mut fields = Vec::new();
    fields.push(0x00);
    fields.push(0x00);
    qpack_literal(":method", "GET", &mut fields);
    qpack_literal(":scheme", "https", &mut fields);
    qpack_literal(":authority", authority, &mut fields);
    qpack_literal(":path", path, &mut fields);
    frame_wrap(frame::HEADERS, &fields)
}

/// Build a HEADERS frame for the CONNECT 200 response.
pub fn encode_connect_response_ok() -> Vec<u8> {
    encode_status_response("200")
}

/// Build a HEADERS frame carrying a single `:status`. Used to reject a
/// non-CONNECT request stream (e.g. `404`) instead of leaving it to hang.
pub fn encode_status_response(status: &str) -> Vec<u8> {
    let mut fields = Vec::new();
    fields.push(0x00);
    fields.push(0x00);
    qpack_literal(":status", status, &mut fields);
    frame_wrap(frame::HEADERS, &fields)
}

/// Wrap a payload as a typed, length-prefixed HTTP/3 frame.
pub fn frame_wrap(frame_type: u64, payload: &[u8]) -> Vec<u8> {
    let len = payload.len() as u64;
    let mut out =
        Vec::with_capacity(varint::width(frame_type) + varint::width(len) + payload.len());
    varint::encode(frame_type, &mut out);
    varint::encode(len, &mut out);
    out.extend_from_slice(payload);
    out
}

/// QPACK static table (RFC 9204 Appendix A) — the complete 99-entry table
/// (indices 0..=98), each an (name, value) pair.
fn qpack_static(index: u64) -> Option<(&'static str, &'static str)> {
    QPACK_STATIC_TABLE
        .get(usize::try_from(index).ok()?)
        .copied()
}

/// RFC 9204 Appendix A: the QPACK static table, indices 0..=98.
const QPACK_STATIC_TABLE: [(&str, &str); 99] = [
    (":authority", ""),
    (":path", "/"),
    ("age", "0"),
    ("content-disposition", ""),
    ("content-length", "0"),
    ("cookie", ""),
    ("date", ""),
    ("etag", ""),
    ("if-modified-since", ""),
    ("if-none-match", ""),
    ("last-modified", ""),
    ("link", ""),
    ("location", ""),
    ("referer", ""),
    ("set-cookie", ""),
    (":method", "CONNECT"),
    (":method", "DELETE"),
    (":method", "GET"),
    (":method", "HEAD"),
    (":method", "OPTIONS"),
    (":method", "POST"),
    (":method", "PUT"),
    (":scheme", "http"),
    (":scheme", "https"),
    (":status", "103"),
    (":status", "200"),
    (":status", "304"),
    (":status", "404"),
    (":status", "503"),
    ("accept", "*/*"),
    ("accept", "application/dns-message"),
    ("accept-encoding", "gzip, deflate, br"),
    ("accept-ranges", "bytes"),
    ("access-control-allow-headers", "cache-control"),
    ("access-control-allow-headers", "content-type"),
    ("access-control-allow-origin", "*"),
    ("cache-control", "max-age=0"),
    ("cache-control", "max-age=2592000"),
    ("cache-control", "max-age=604800"),
    ("cache-control", "no-cache"),
    ("cache-control", "no-store"),
    ("cache-control", "public, max-age=31536000"),
    ("content-encoding", "br"),
    ("content-encoding", "gzip"),
    ("content-type", "application/dns-message"),
    ("content-type", "application/javascript"),
    ("content-type", "application/json"),
    ("content-type", "application/x-www-form-urlencoded"),
    ("content-type", "image/gif"),
    ("content-type", "image/jpeg"),
    ("content-type", "image/png"),
    ("content-type", "text/css"),
    ("content-type", "text/html; charset=utf-8"),
    ("content-type", "text/plain"),
    ("content-type", "text/plain;charset=utf-8"),
    ("range", "bytes=0-"),
    ("strict-transport-security", "max-age=31536000"),
    (
        "strict-transport-security",
        "max-age=31536000; includesubdomains",
    ),
    (
        "strict-transport-security",
        "max-age=31536000; includesubdomains; preload",
    ),
    ("vary", "accept-encoding"),
    ("vary", "origin"),
    ("x-content-type-options", "nosniff"),
    ("x-xss-protection", "1; mode=block"),
    (":status", "100"),
    (":status", "204"),
    (":status", "206"),
    (":status", "302"),
    (":status", "400"),
    (":status", "403"),
    (":status", "421"),
    (":status", "425"),
    (":status", "500"),
    ("accept-language", ""),
    ("access-control-allow-credentials", "FALSE"),
    ("access-control-allow-credentials", "TRUE"),
    ("access-control-allow-headers", "*"),
    ("access-control-allow-methods", "get"),
    ("access-control-allow-methods", "get, post, options"),
    ("access-control-allow-methods", "options"),
    ("access-control-expose-headers", "content-length"),
    ("access-control-request-headers", "content-type"),
    ("access-control-request-method", "get"),
    ("access-control-request-method", "post"),
    ("alt-svc", "clear"),
    ("authorization", ""),
    (
        "content-security-policy",
        "script-src 'none'; object-src 'none'; base-uri 'none'",
    ),
    ("early-data", "1"),
    ("expect-ct", ""),
    ("forwarded", ""),
    ("if-range", ""),
    ("origin", ""),
    ("purpose", "prefetch"),
    ("server", ""),
    ("timing-allow-origin", "*"),
    ("upgrade-insecure-requests", "1"),
    ("user-agent", ""),
    ("x-forwarded-for", ""),
    ("x-frame-options", "deny"),
    ("x-frame-options", "sameorigin"),
];

/// Decode a QPACK field section into (name, value) pairs without a dynamic
/// table (RIC must be 0; dynamic refs fail). Prefer [`decode_field_section`]
/// when a [`QpackDecoder`] is available.
pub fn decode_literal_headers(buf: &[u8]) -> Option<Vec<HeaderField>> {
    let decoder = QpackDecoder::disabled();
    decode_field_section(buf, &decoder)
        .ok()
        .map(|(headers, _)| headers)
}

/// Resolve a relative dynamic reference. A section may not reference an entry
/// beyond its Required Insert Count (RFC 9204 §4.5.1), so a larger absolute
/// index is malformed even when the table happens to hold it.
fn dynamic_relative(
    decoder: &QpackDecoder,
    relative: u64,
    base: u64,
    ric: u64,
) -> Result<(&str, &str), QpackError> {
    let abs = base.checked_sub(relative).ok_or(QpackError::Invalid)?;
    if abs > ric {
        return Err(QpackError::Invalid);
    }
    decoder.table.get_absolute(abs).ok_or(QpackError::Invalid)
}

/// Resolve a post-base dynamic reference, bounded like [`dynamic_relative`].
fn dynamic_post_base(
    decoder: &QpackDecoder,
    post: u64,
    base: u64,
    ric: u64,
) -> Result<(&str, &str), QpackError> {
    let abs = base
        .checked_add(post)
        .and_then(|a| a.checked_add(1))
        .ok_or(QpackError::Invalid)?;
    if abs > ric {
        return Err(QpackError::Invalid);
    }
    decoder.table.get_absolute(abs).ok_or(QpackError::Invalid)
}

/// Running size and count of the fields decoded so far in one section.
struct SectionBudget {
    size: usize,
    fields: usize,
}

impl SectionBudget {
    fn new() -> Self {
        Self { size: 0, fields: 0 }
    }

    /// Account for one more field before it is copied out of the table or wire.
    fn charge(&mut self, name_len: usize, value_len: usize) -> Result<(), QpackError> {
        self.fields += 1;
        self.size = self
            .size
            .saturating_add(name_len)
            .saturating_add(value_len)
            .saturating_add(32);
        if self.fields > MAX_FIELD_COUNT || self.size > MAX_FIELD_SECTION_SIZE {
            return Err(QpackError::TooLarge);
        }
        Ok(())
    }
}

/// Decode a QPACK field section against decoder dynamic-table state.
///
/// Supports static/dynamic Indexed Field Lines, Literal With Name Reference
/// (static or dynamic), Literal With Literal Name, and Post-Base forms.
/// Returns [`QpackError::Blocked`] when Required Insert Count exceeds known
/// inserts (caller may wait for encoder-stream data), or [`QpackError::Invalid`]
/// for OOB / malformed / abuse, or [`QpackError::TooLarge`] once the decoded
/// fields exceed [`MAX_FIELD_SECTION_SIZE`] / [`MAX_FIELD_COUNT`] (decoding stops
/// there, so a tiny section cannot expand into a huge allocation).
/// On success returns `(headers, required_insert_count)`.
pub fn decode_field_section(
    buf: &[u8],
    decoder: &QpackDecoder,
) -> Result<(Vec<HeaderField>, u64), QpackError> {
    let mut out = Vec::new();
    let ric = decode_field_section_into(buf, decoder, &mut out)?;
    Ok((out, ric))
}

fn decode_field_section_into(
    mut buf: &[u8],
    decoder: &QpackDecoder,
    out: &mut Vec<HeaderField>,
) -> Result<u64, QpackError> {
    if buf.len() < 2 {
        return Err(QpackError::Invalid);
    }
    let (encoded_ric, n_ric) = qpack_int_decode(buf, 8).ok_or(QpackError::Invalid)?;
    buf = buf.get(n_ric..).ok_or(QpackError::Invalid)?;
    let ric = decode_required_insert_count(
        encoded_ric,
        decoder.table.max_capacity(),
        decoder.table.insert_count(),
    )?;
    if ric > decoder.table.insert_count() {
        return Err(QpackError::Blocked);
    }
    if buf.is_empty() {
        return Err(QpackError::Invalid);
    }
    let s_bit = buf[0] & 0x80 != 0;
    let (delta_base, n_base) = qpack_int_decode(buf, 7).ok_or(QpackError::Invalid)?;
    buf = buf.get(n_base..).ok_or(QpackError::Invalid)?;
    let base = if !s_bit {
        ric.checked_add(delta_base).ok_or(QpackError::Invalid)?
    } else {
        ric.checked_sub(delta_base)
            .ok_or(QpackError::Invalid)?
            .checked_sub(1)
            .ok_or(QpackError::Invalid)?
    };

    let mut budget = SectionBudget::new();
    while !buf.is_empty() {
        let first = *buf.first().ok_or(QpackError::Invalid)?;
        if first & 0x80 != 0 {
            // Indexed Field Line: 1 T index(6).
            let static_table = first & 0x40 != 0;
            let (idx, n) = qpack_int_decode(buf, 6).ok_or(QpackError::Invalid)?;
            buf = buf.get(n..).ok_or(QpackError::Invalid)?;
            let (name, value) = if static_table {
                let (n, v) = qpack_static(idx).ok_or(QpackError::Invalid)?;
                budget.charge(n.len(), v.len())?;
                (Cow::Borrowed(n), Cow::Borrowed(v))
            } else {
                let (n, v) = dynamic_relative(decoder, idx, base, ric)?;
                budget.charge(n.len(), v.len())?;
                (Cow::Owned(n.to_string()), Cow::Owned(v.to_string()))
            };
            out.push((name, value));
        } else if first & 0x40 != 0 {
            // Literal Field Line With Name Reference: 01 N T index(4).
            let static_table = first & 0x10 != 0;
            let (idx, n) = qpack_int_decode(buf, 4).ok_or(QpackError::Invalid)?;
            buf = buf.get(n..).ok_or(QpackError::Invalid)?;
            let name = if static_table {
                Cow::Borrowed(qpack_static(idx).ok_or(QpackError::Invalid)?.0)
            } else {
                Cow::Owned(dynamic_relative(decoder, idx, base, ric)?.0.to_string())
            };
            let value: Cow<'static, str> =
                Cow::Owned(read_qpack_string(&mut buf).ok_or(QpackError::Invalid)?);
            budget.charge(name.len(), value.len())?;
            out.push((name, value));
        } else if first & 0x20 != 0 {
            // Literal Field Line With Literal Name: 001 N H nameLen(3).
            let huffman = first & 0x08 != 0;
            let (nlen, n1) = qpack_int_decode(buf, 3).ok_or(QpackError::Invalid)?;
            buf = buf.get(n1..).ok_or(QpackError::Invalid)?;
            let nlen_us = usize::try_from(nlen).map_err(|_| QpackError::Invalid)?;
            let raw = buf.get(..nlen_us).ok_or(QpackError::Invalid)?;
            buf = buf.get(nlen_us..).ok_or(QpackError::Invalid)?;
            let name: Cow<'static, str> =
                Cow::Owned(decode_qpack_bytes(raw, huffman).ok_or(QpackError::Invalid)?);
            let value: Cow<'static, str> =
                Cow::Owned(read_qpack_string(&mut buf).ok_or(QpackError::Invalid)?);
            budget.charge(name.len(), value.len())?;
            out.push((name, value));
        } else if first & 0x10 != 0 {
            // Indexed Field Line With Post-Base Index: 0001 index(4).
            let (idx, n) = qpack_int_decode(buf, 4).ok_or(QpackError::Invalid)?;
            buf = buf.get(n..).ok_or(QpackError::Invalid)?;
            let (n, v) = dynamic_post_base(decoder, idx, base, ric)?;
            budget.charge(n.len(), v.len())?;
            let (name, value) = (Cow::Owned(n.to_string()), Cow::Owned(v.to_string()));
            out.push((name, value));
        } else {
            // Literal Field Line With Post-Base Name Reference: 0000 N index(3).
            let (idx, n) = qpack_int_decode(buf, 3).ok_or(QpackError::Invalid)?;
            buf = buf.get(n..).ok_or(QpackError::Invalid)?;
            let name: Cow<'static, str> =
                Cow::Owned(dynamic_post_base(decoder, idx, base, ric)?.0.to_string());
            let value: Cow<'static, str> =
                Cow::Owned(read_qpack_string(&mut buf).ok_or(QpackError::Invalid)?);
            budget.charge(name.len(), value.len())?;
            out.push((name, value));
        }
    }
    Ok(ric)
}

/// Locate a string literal at the start of `buf` (1-bit Huffman flag, 7-bit
/// length prefix, bytes) without decoding it. Returns `(huffman, start, end)`
/// of the payload, `Ok(None)` while more bytes could complete it, and an error
/// for an overflowing length or one above `max_len`.
fn qpack_string_span(buf: &[u8], max_len: u64) -> Result<Option<(bool, usize, usize)>, QpackError> {
    let Some(&first) = buf.first() else {
        return Ok(None);
    };
    let Some((len, start)) = qpack_int_parse(buf, 7)? else {
        return Ok(None);
    };
    if len > max_len {
        return Err(QpackError::Invalid);
    }
    let end = start
        .checked_add(usize::try_from(len).map_err(|_| QpackError::Invalid)?)
        .ok_or(QpackError::Invalid)?;
    if buf.len() < end {
        return Ok(None);
    }
    Ok(Some((first & 0x80 != 0, start, end)))
}

/// Read a complete QPACK string literal from a field section and advance past
/// it. Decodes HPACK Huffman when the flag is set.
fn read_qpack_string(buf: &mut &[u8]) -> Option<String> {
    let (huffman, start, end) = qpack_string_span(buf, u64::MAX).ok()??;
    let raw = &buf[start..end];
    *buf = &buf[end..];
    decode_qpack_bytes(raw, huffman)
}

#[cfg(test)]
thread_local! {
    /// Huffman decodes performed on this thread, to prove a partial instruction is not re-decoded.
    static HUFFMAN_DECODES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Decode QPACK string bytes, applying HPACK Huffman decoding when `huffman` is set.
fn decode_qpack_bytes(raw: &[u8], huffman: bool) -> Option<String> {
    if huffman {
        #[cfg(test)]
        HUFFMAN_DECODES.with(|c| c.set(c.get() + 1));
        let mut out = Vec::new();
        httlib_huffman::decode(raw, &mut out, httlib_huffman::DecoderSpeed::ThreeBits).ok()?;
        String::from_utf8(out).ok()
    } else {
        std::str::from_utf8(raw).ok().map(|s| s.to_string())
    }
}

/// Decode an N-bit-prefix integer (RFC 7541 §5.1). `Ok(None)` means the
/// continuation bytes seen so far are all valid but the integer is not
/// finished; an integer that cannot fit in a u64 is an error at the byte that
/// proves it, so it can never be mistaken for one still arriving.
fn qpack_int_parse(buf: &[u8], n: u8) -> Result<Option<(u64, usize)>, QpackError> {
    let max = (1u64 << n) - 1;
    let Some(&b0) = buf.first() else {
        return Ok(None);
    };
    let first = u64::from(b0) & max;
    if first < max {
        return Ok(Some((first, 1)));
    }
    let mut value = max;
    let mut shift = 0u32;
    let mut i = 1usize;
    loop {
        let Some(&b) = buf.get(i) else {
            return Ok(None);
        };
        let low = u64::from(b & 0x7f);
        // The tenth byte sits at shift 63, where only one bit is left.
        if shift == 63 && low > 1 {
            return Err(QpackError::Invalid);
        }
        value = value.checked_add(low << shift).ok_or(QpackError::Invalid)?;
        i += 1;
        if b & 0x80 == 0 {
            return Ok(Some((value, i)));
        }
        shift += 7;
        if shift > 63 {
            return Err(QpackError::Invalid);
        }
    }
}

/// [`qpack_int_parse`] for complete input: incomplete and invalid both give `None`.
fn qpack_int_decode(buf: &[u8], n: u8) -> Option<(u64, usize)> {
    qpack_int_parse(buf, n).ok().flatten()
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

#[cfg(test)]
mod tests {
    use super::*;

    /// Deterministic, dependency-free xorshift64* PRNG for reproducible
    /// robustness fuzzing of the hand-rolled parsers.
    struct Rng(u64);
    impl Rng {
        fn next_u64(&mut self) -> u64 {
            let mut x = self.0;
            x ^= x >> 12;
            x ^= x << 25;
            x ^= x >> 27;
            self.0 = x;
            x.wrapping_mul(0x2545_f491_4f6c_dd1d)
        }
        fn bytes(&mut self, max_len: usize) -> Vec<u8> {
            let len = (self.next_u64() as usize) % (max_len + 1);
            (0..len).map(|_| self.next_u64() as u8).collect()
        }
    }

    // Robustness fuzz: feed many random + adversarial byte sequences to every
    // hand-rolled H3/QPACK parser and assert none panics (a panic in wasm
    // aborts and poisons the whole registry). Returning None/Some is fine — the
    // property under test is "never panics on hostile input".
    #[test]
    fn parsers_never_panic_on_random_input() {
        let mut rng = Rng(0x9e37_79b9_7f4a_7c15);
        for _ in 0..200_000 {
            let buf = rng.bytes(64);
            let _ = crate::varint::decode(&buf);
            let _ = qpack_int_decode(&buf, (rng.next_u64() as u8 & 7) + 1);
            let _ = parse_settings(&buf);
            let _ = decode_literal_headers(&buf);
            let mut dec = QpackDecoder::default();
            let _ = feed_encoder_stream(&mut dec, &buf);
            let _ = decode_field_section(&buf, &dec);
            let _ = unwrap_datagram(&buf);
        }
    }

    // Structured adversarial inputs: valid-looking frames with mutated /
    // maximal varint length fields, all-continuation QPACK integers, and
    // truncations — the paths most likely to overflow or over-allocate.
    #[test]
    fn parsers_never_panic_on_structured_adversarial_input() {
        // QPACK integer with the maximum continuation run.
        let mut overlong = vec![0xffu8];
        overlong.extend(std::iter::repeat_n(0x80u8, 64));
        overlong.push(0x00);
        assert!(qpack_int_decode(&overlong, 8).is_none());

        // SETTINGS payload whose declared varint lengths are maximal.
        let mut settings = Vec::new();
        crate::varint::encode(u64::MAX, &mut settings); // id
        crate::varint::encode(u64::MAX, &mut settings); // value
        let _ = parse_settings(&settings);

        // Truncations of a valid datagram wrapper must not panic.
        let wrapped = wrap_datagram(8, b"payload");
        for cut in 0..=wrapped.len() {
            let _ = unwrap_datagram(&wrapped[..cut]);
        }
    }

    #[test]
    fn control_preamble_roundtrips_settings() {
        let buf = encode_control_preamble(16);
        let (st, n0) = varint::decode(&buf).unwrap();
        assert_eq!(st, stream_type::CONTROL);
        let rest = &buf[n0..];
        let (ft, n1) = varint::decode(rest).unwrap();
        assert_eq!(ft, frame::SETTINGS);
        let rest = &rest[n1..];
        let (len, n2) = varint::decode(rest).unwrap();
        let payload = &rest[n2..n2 + len as usize];
        let s = parse_settings(payload).unwrap();
        assert!(s.webtransport && s.h3_datagram && s.connect_protocol);
        assert_eq!(s.max_sessions, 16);
        // Default preamble stays Chromium-safe (zero dynamic table).
        assert_eq!(s.qpack_max_table_capacity, 0);
        assert_eq!(s.qpack_blocked_streams, 0);

        let buf_dyn = encode_control_preamble_with(16, &QpackLocalSettings::default());
        let rest = &buf_dyn[varint::decode(&buf_dyn).unwrap().1..];
        let (ft, n1) = varint::decode(rest).unwrap();
        assert_eq!(ft, frame::SETTINGS);
        let rest = &rest[n1..];
        let (len, n2) = varint::decode(rest).unwrap();
        let s_dyn = parse_settings(&rest[n2..n2 + len as usize]).unwrap();
        assert_eq!(
            s_dyn.qpack_max_table_capacity,
            DEFAULT_QPACK_MAX_TABLE_CAPACITY
        );
        assert_eq!(s_dyn.qpack_blocked_streams, DEFAULT_QPACK_BLOCKED_STREAMS);
    }

    #[test]
    fn max_sessions_uses_chromium_draft07_codepoint() {
        // Regression: the setting id must be the real draft-07/Chromium
        // SETTINGS_WEBTRANS_MAX_SESSIONS_DRAFT07 (0xc671706a). A self-consistent
        // round-trip through our own parser can't catch a fabricated id, so
        // assert the exact varint bytes appear on the wire.
        assert_eq!(setting::WEBTRANSPORT_MAX_SESSIONS, 0xc671_706a);
        let mut id_bytes = Vec::new();
        varint::encode(setting::WEBTRANSPORT_MAX_SESSIONS, &mut id_bytes);
        let buf = encode_control_preamble(42);
        assert!(
            buf.windows(id_bytes.len())
                .any(|w| w == id_bytes.as_slice()),
            "max-sessions codepoint 0xc671706a must appear in the SETTINGS frame"
        );
    }

    #[test]
    fn control_preamble_can_advertise_zero_qpack_for_compat() {
        let buf = encode_control_preamble_with(1, &QpackLocalSettings::disabled());
        let (st, n0) = varint::decode(&buf).unwrap();
        assert_eq!(st, stream_type::CONTROL);
        let rest = &buf[n0..];
        let (ft, n1) = varint::decode(rest).unwrap();
        assert_eq!(ft, frame::SETTINGS);
        let rest = &rest[n1..];
        let (len, n2) = varint::decode(rest).unwrap();
        let payload = &rest[n2..n2 + len as usize];
        let s = parse_settings(payload).unwrap();
        assert_eq!(s.qpack_max_table_capacity, 0);
        assert_eq!(s.qpack_blocked_streams, 0);
    }

    fn settings_payload(preamble: &[u8]) -> &[u8] {
        let (_, n0) = varint::decode(preamble).unwrap();
        let rest = &preamble[n0..];
        let (_, n1) = varint::decode(rest).unwrap();
        let rest = &rest[n1..];
        let (len, n2) = varint::decode(rest).unwrap();
        &rest[n2..n2 + len as usize]
    }

    fn encode_pairs(pairs: &[(u64, u64)]) -> Vec<u8> {
        let mut payload = Vec::new();
        for &(id, val) in pairs {
            varint::encode(id, &mut payload);
            varint::encode(val, &mut payload);
        }
        payload
    }

    #[test]
    fn safari_settings_fill_the_flow_control_fields() {
        let s = parse_settings(&encode_pairs(&[
            (0x1, 16383),
            (0x7, 100),
            (0x33, 1),
            (0x1f * 12345 + 0x21, 0),
            (setting::WEBTRANSPORT_MAX_SESSIONS, 1),
            (setting::WT_MAX_SESSIONS_D13, 1),
            (setting::WT_INITIAL_MAX_DATA, 8_388_608),
            (setting::WT_INITIAL_MAX_STREAMS_UNI, 100),
            (setting::WT_INITIAL_MAX_STREAMS_BIDI, 100),
        ]))
        .unwrap();
        assert_eq!(s.max_sessions, 1);
        assert_eq!(s.max_sessions_d13, 1);
        assert_eq!(s.wt_initial_max_data, 8_388_608);
        assert_eq!(s.wt_initial_max_streams_uni, 100);
        assert_eq!(s.wt_initial_max_streams_bidi, 100);
        assert_eq!(s.qpack_max_table_capacity, 16383);
        assert_eq!(s.qpack_blocked_streams, 100);
        assert!(s.h3_datagram);
        assert_eq!(s.raw.len(), 9);
    }

    #[test]
    fn firefox_settings_leave_the_flow_control_fields_zero() {
        let s = parse_settings(&encode_pairs(&[
            (0x1, 65536),
            (0x7, 20),
            (setting::ENABLE_WEBTRANSPORT, 1),
            (0xffd277, 1),
            (0x33, 1),
            (0x8, 1),
        ]))
        .unwrap();
        assert!(s.webtransport);
        assert_eq!(s.max_sessions, 0);
        assert_eq!(s.max_sessions_d13, 0);
        assert_eq!(s.wt_initial_max_data, 0);
        assert_eq!(s.wt_initial_max_streams_uni, 0);
        assert_eq!(s.wt_initial_max_streams_bidi, 0);
        assert_eq!(s.max_sessions_any(), 0);
    }

    #[test]
    fn max_sessions_any_is_the_larger_codepoint() {
        let with = |a, b| PeerSettings {
            max_sessions: a,
            max_sessions_d13: b,
            ..PeerSettings::default()
        };
        assert_eq!(with(2, 0).max_sessions_any(), 2);
        assert_eq!(with(0, 3).max_sessions_any(), 3);
        assert_eq!(with(5, 3).max_sessions_any(), 5);
        assert_eq!(with(1, 1).max_sessions_any(), 1);
    }

    #[test]
    fn parse_settings_records_raw_pairs_in_order_and_caps_them() {
        let mut payload = Vec::new();
        for (id, val) in [
            (0x99u64, 7u64),
            (setting::ENABLE_WEBTRANSPORT, 1),
            (0x5, 1 << 60),
        ] {
            varint::encode(id, &mut payload);
            varint::encode(val, &mut payload);
        }
        let s = parse_settings(&payload).unwrap();
        assert_eq!(
            s.raw,
            vec![(0x99, 7), (setting::ENABLE_WEBTRANSPORT, 1), (0x5, 1 << 60)]
        );
        assert!(s.webtransport);

        let mut many = Vec::new();
        for i in 0..(MAX_RAW_SETTINGS as u64 + 10) {
            varint::encode(0x100 + i, &mut many);
            varint::encode(i, &mut many);
        }
        let s = parse_settings(&many).unwrap();
        assert_eq!(s.raw.len(), MAX_RAW_SETTINGS);
        assert_eq!(s.raw[MAX_RAW_SETTINGS - 1], (0x100 + 63, 63));
    }

    #[test]
    fn extra_settings_are_appended_and_round_trip() {
        let qpack = QpackLocalSettings::disabled();
        let extra = [
            (setting::WT_INITIAL_MAX_STREAMS_UNI, 1u64 << 60),
            (setting::WT_INITIAL_MAX_STREAMS_BIDI, 1 << 60),
            (setting::WT_INITIAL_MAX_DATA, (1 << 62) - 1),
        ];
        let buf = encode_control_preamble_with_extra(2, &qpack, &extra);
        let s = parse_settings(settings_payload(&buf)).unwrap();
        assert_eq!(&s.raw[s.raw.len() - 3..], &extra);
        assert_eq!(s.max_sessions, 2);
        let plain =
            parse_settings(settings_payload(&encode_control_preamble_with(2, &qpack))).unwrap();
        assert_eq!(plain.raw.len() + 3, s.raw.len());
    }

    #[test]
    fn empty_extra_is_byte_identical_to_the_plain_encoder() {
        let qpack = QpackLocalSettings::default();
        assert_eq!(
            encode_control_preamble_with_extra(5, &qpack, &[]),
            encode_control_preamble_with(5, &qpack)
        );
    }

    #[test]
    fn advertised_settings_capacity_matches_decoder_default() {
        let buf = encode_control_preamble(2);
        let rest = &buf[varint::decode(&buf).unwrap().1..];
        let (ft, n1) = varint::decode(rest).unwrap();
        assert_eq!(ft, frame::SETTINGS);
        let rest = &rest[n1..];
        let (len, n2) = varint::decode(rest).unwrap();
        let s = parse_settings(&rest[n2..n2 + len as usize]).unwrap();
        let dec = QpackDecoder::default();
        assert_eq!(s.qpack_max_table_capacity, dec.max_table_capacity());
        assert_eq!(s.qpack_blocked_streams, dec.max_blocked_streams());
        assert_eq!(s.qpack_max_table_capacity, 0);
        assert_eq!(s.qpack_blocked_streams, 0);

        let settings = QpackLocalSettings::default();
        let buf_dyn = encode_control_preamble_with(2, &settings);
        let rest = &buf_dyn[varint::decode(&buf_dyn).unwrap().1..];
        let (ft, n1) = varint::decode(rest).unwrap();
        assert_eq!(ft, frame::SETTINGS);
        let rest = &rest[n1..];
        let (len, n2) = varint::decode(rest).unwrap();
        let s_dyn = parse_settings(&rest[n2..n2 + len as usize]).unwrap();
        let dec_dyn = QpackDecoder::new(&settings);
        assert_eq!(s_dyn.qpack_max_table_capacity, dec_dyn.max_table_capacity());
        assert_eq!(s_dyn.qpack_blocked_streams, dec_dyn.max_blocked_streams());
    }

    fn qpack_test_decoder() -> QpackDecoder {
        QpackDecoder::new(&QpackLocalSettings {
            max_table_capacity: 4096,
            max_blocked_streams: 16,
        })
    }

    #[test]
    fn encoder_stream_literal_name_overlong_length_is_invalid() {
        // 01 H=0 nameLen prefix 31 + continuation: declares a ~4 GiB name.
        let mut dec = qpack_test_decoder();
        let data = [0x5f, 0xff, 0xff, 0xff, 0xff, 0x0f];
        assert!(matches!(
            feed_encoder_stream(&mut dec, &data),
            Err(QpackError::Invalid)
        ));
    }

    #[test]
    fn encoder_stream_literal_name_value_overlong_length_is_invalid() {
        // Name "a" is complete; the value declares a ~4 GiB length.
        let mut dec = qpack_test_decoder();
        let data = [0x41, b'a', 0x7f, 0xff, 0xff, 0xff, 0xff, 0x0f];
        assert!(matches!(
            feed_encoder_stream(&mut dec, &data),
            Err(QpackError::Invalid)
        ));
    }

    #[test]
    fn encoder_stream_name_ref_overlong_value_length_is_invalid() {
        // Insert With Name Reference, static index 1, value declares ~4 GiB.
        let mut dec = qpack_test_decoder();
        let data = [0xc1, 0x7f, 0xff, 0xff, 0xff, 0xff, 0x0f];
        assert!(matches!(
            feed_encoder_stream(&mut dec, &data),
            Err(QpackError::Invalid)
        ));
    }

    #[test]
    fn encoder_stream_in_range_incomplete_instruction_waits() {
        let mut dec = qpack_test_decoder();
        // Literal name declares 10 bytes but only 2 arrive.
        assert_eq!(
            feed_encoder_stream(&mut dec, &[0x4a, b'a', b'b']).unwrap(),
            0
        );
        // Name-reference value declares 10 bytes but none arrive.
        assert_eq!(feed_encoder_stream(&mut dec, &[0xc1, 0x0a]).unwrap(), 0);
        // Literal name complete, value length present but bytes missing.
        assert_eq!(
            feed_encoder_stream(&mut dec, &[0x41, b'a', 0x05, b'x']).unwrap(),
            0
        );
    }

    #[test]
    fn dynamic_qpack_insert_index_roundtrip() {
        let mut enc = QpackEncoder::new(4096);
        let mut dec = QpackDecoder::new(&QpackLocalSettings {
            max_table_capacity: 4096,
            max_blocked_streams: 16,
        });

        let mut enc_stream = enc.set_capacity_instruction(4096).unwrap();
        enc_stream.extend(
            enc.insert_literal_instruction(":protocol", "webtransport")
                .unwrap(),
        );
        let consumed = feed_encoder_stream(&mut dec, &enc_stream).unwrap();
        assert_eq!(consumed, enc_stream.len());
        assert_eq!(dec.table().insert_count(), 1);
        assert_eq!(
            dec.table().get_absolute(1),
            Some((":protocol", "webtransport"))
        );

        let section = enc.encode_indexed_newest_section().unwrap();
        let (hdrs, ric) = decode_field_section(&section, &dec).unwrap();
        assert_eq!(ric, 1);
        assert_eq!(hdrs, vec![(":protocol".into(), "webtransport".into())]);
        let ack = encode_section_acknowledgement(0);
        assert!(!ack.is_empty());
        let ici = encode_insert_count_increment(1);
        let (n, delta, _acks) = feed_decoder_stream(&ici).unwrap();
        assert_eq!(n, ici.len());
        assert_eq!(delta, 1);
    }

    #[test]
    fn peer_ici_advances_encoder_known_received_count() {
        let mut enc = QpackEncoder::new(4096);
        enc.set_capacity_instruction(4096).unwrap();
        enc.insert_literal_instruction(":method", "CONNECT")
            .unwrap();
        assert_eq!(enc.known_received_count(), 0);
        enc.note_peer_ici(1).unwrap();
        assert_eq!(enc.known_received_count(), 1);
        // More than was inserted is an error and changes nothing.
        assert_eq!(enc.note_peer_ici(99), Err(QpackError::Invalid));
        assert_eq!(enc.known_received_count(), 1);
        assert_eq!(enc.note_peer_ici(u64::MAX), Err(QpackError::Invalid));
        assert_eq!(enc.known_received_count(), 1);
        enc.insert_literal_instruction("x", "y").unwrap();
        enc.note_peer_ici(1).unwrap();
        assert_eq!(enc.known_received_count(), enc.table.insert_count());
        enc.note_section_ack(enc.table.insert_count());
        assert_eq!(enc.known_received_count(), enc.table.insert_count());
    }

    #[test]
    fn encode_connect_request_with_indexes_when_capacity_nonzero() {
        let mut enc = QpackEncoder::new(4096);
        let encoded = encode_connect_request_with(&mut enc, "localhost", "/").unwrap();
        assert!(encoded.ric > 0);
        assert!(!encoded.encoder_stream.is_empty());

        let mut dec = QpackDecoder::new(&QpackLocalSettings {
            max_table_capacity: 4096,
            max_blocked_streams: 16,
        });
        let n = feed_encoder_stream(&mut dec, &encoded.encoder_stream).unwrap();
        assert_eq!(n, encoded.encoder_stream.len());
        // Strip H3 HEADERS frame wrapper to get field section.
        let (ft, n0) = varint::decode(&encoded.headers_frame).unwrap();
        assert_eq!(ft, frame::HEADERS);
        let rest = &encoded.headers_frame[n0..];
        let (len, n2) = varint::decode(rest).unwrap();
        let section = &rest[n2..n2 + len as usize];
        let (hdrs, ric) = decode_field_section(section, &dec).unwrap();
        assert_eq!(ric, encoded.ric);
        assert!(hdrs.iter().any(|(n, v)| n == ":method" && v == "CONNECT"));
        assert!(hdrs
            .iter()
            .any(|(n, v)| n == ":protocol" && v == "webtransport"));
    }

    /// Decoder whose table holds one `value_len`-byte entry, and a section of
    /// `refs` one-byte indexed references to it.
    fn section_of_refs_to_one_big_entry(value_len: usize, refs: usize) -> (QpackDecoder, Vec<u8>) {
        let mut dec = QpackDecoder::new(&QpackLocalSettings {
            max_table_capacity: 65536,
            max_blocked_streams: 16,
        });
        let mut enc_stream = Vec::new();
        qpack_int(0x20, 5, 65536, &mut enc_stream);
        qpack_int(0x40, 5, 1, &mut enc_stream);
        enc_stream.push(b'x');
        qpack_int(0x00, 7, value_len as u64, &mut enc_stream);
        enc_stream.extend(std::iter::repeat(b'v').take(value_len));
        assert_eq!(
            feed_encoder_stream(&mut dec, &enc_stream).unwrap(),
            enc_stream.len()
        );
        // RIC 1 with MaxEntries 2048 encodes as 2; Base = RIC.
        let mut section = vec![0x02, 0x00];
        section.extend(std::iter::repeat(0x80).take(refs));
        (dec, section)
    }

    #[test]
    fn a_small_section_cannot_expand_past_the_decoded_budget() {
        let (dec, section) = section_of_refs_to_one_big_entry(40_000, 1000);
        assert!(section.len() < 1100);
        let mut decoded = Vec::new();
        assert_eq!(
            decode_field_section_into(&section, &dec, &mut decoded),
            Err(QpackError::TooLarge)
        );
        // 40 KB per field: the second one crosses 64 KiB, so decoding stops there.
        assert_eq!(decoded.len(), 1);
        assert_eq!(
            decode_field_section(&section, &dec),
            Err(QpackError::TooLarge)
        );
    }

    #[test]
    fn a_section_within_the_budget_decodes_in_full() {
        let (dec, section) = section_of_refs_to_one_big_entry(1000, 60);
        let (headers, ric) = decode_field_section(&section, &dec).unwrap();
        assert_eq!((headers.len(), ric), (60, 1));
    }

    #[test]
    fn a_static_only_section_over_the_field_count_cap_is_rejected() {
        let dec = QpackDecoder::disabled();
        let mut section = vec![0x00, 0x00];
        // Indexed static `:method CONNECT` (index 15), one byte per field.
        section.extend(std::iter::repeat(0xc0 | 15).take(MAX_FIELD_COUNT));
        assert_eq!(
            decode_field_section(&section, &dec).unwrap().0.len(),
            MAX_FIELD_COUNT
        );
        section.push(0xc0 | 15);
        let mut decoded = Vec::new();
        assert_eq!(
            decode_field_section_into(&section, &dec, &mut decoded),
            Err(QpackError::TooLarge)
        );
        assert_eq!(decoded.len(), MAX_FIELD_COUNT);
    }

    #[test]
    fn a_long_literal_value_over_the_budget_is_rejected() {
        let dec = QpackDecoder::disabled();
        let mut section = vec![0x00, 0x00];
        qpack_literal(":path", &"p".repeat(MAX_FIELD_SECTION_SIZE), &mut section);
        assert_eq!(
            decode_field_section(&section, &dec),
            Err(QpackError::TooLarge)
        );
    }

    #[test]
    fn a_large_but_legitimate_connect_request_still_decodes() {
        let path = format!("/{}", "a".repeat(8000));
        let frame = encode_connect_request("example.com", &path);
        let (_, n0) = varint::decode(&frame).unwrap();
        let (len, n1) = varint::decode(&frame[n0..]).unwrap();
        let hdrs = decode_literal_headers(&frame[n0 + n1..n0 + n1 + len as usize]).unwrap();
        assert_eq!(hdrs.len(), 5);
    }

    #[test]
    fn settings_advertise_the_field_section_limit_and_tolerate_receiving_it() {
        let preamble = encode_control_preamble(1);
        let (_, n0) = varint::decode(&preamble).unwrap(); // stream type
        let (_, n1) = varint::decode(&preamble[n0..]).unwrap(); // frame type
        let (len, n2) = varint::decode(&preamble[n0 + n1..]).unwrap();
        let payload = &preamble[n0 + n1 + n2..n0 + n1 + n2 + len as usize];
        let mut rest = payload;
        let mut found = None;
        while !rest.is_empty() {
            let (id, a) = varint::decode(rest).unwrap();
            let (val, b) = varint::decode(&rest[a..]).unwrap();
            rest = &rest[a + b..];
            if id == setting::MAX_FIELD_SECTION_SIZE {
                found = Some(val);
            }
        }
        assert_eq!(found, Some(MAX_FIELD_SECTION_SIZE as u64));
        // And a peer's copy of the setting parses without disturbing the rest.
        let ps = parse_settings(payload).unwrap();
        assert!(ps.webtransport && ps.h3_datagram);
    }

    #[test]
    fn encoder_awaiting_the_peer_stays_literal_until_settings_arrive() {
        let mut enc = QpackEncoder::awaiting_peer(4096);
        let encoded = encode_connect_request_with(&mut enc, "localhost", "/").unwrap();
        assert_eq!(encoded.ric, 0);
        assert!(encoded.encoder_stream.is_empty());
        assert_eq!(enc.table().insert_count(), 0);
    }

    #[test]
    fn peer_settings_cap_the_encoder_at_the_smaller_capacity() {
        let mut enc = QpackEncoder::awaiting_peer(4096);
        enc.apply_peer_settings(1024, 16);
        assert_eq!(enc.table().max_capacity(), 1024);
        let mut enc = QpackEncoder::awaiting_peer(512);
        enc.apply_peer_settings(4096, 16);
        assert_eq!(enc.table().max_capacity(), 512);
        // A peer that advertises nothing (the RFC default) keeps us literal.
        let mut enc = QpackEncoder::awaiting_peer(4096);
        enc.apply_peer_settings(0, 16);
        let encoded = encode_connect_request_with(&mut enc, "localhost", "/").unwrap();
        assert_eq!((encoded.ric, encoded.encoder_stream.len()), (0, 0));
    }

    #[test]
    fn required_insert_count_is_encoded_against_the_peer_maximum() {
        let mut enc = QpackEncoder::awaiting_peer(4096);
        enc.apply_peer_settings(1024, 16);
        let encoded = encode_connect_request_with(&mut enc, "localhost", "/").unwrap();
        // The decoder advertised 1024, so it decodes with MaxEntries 32.
        let mut dec = QpackDecoder::new(&QpackLocalSettings {
            max_table_capacity: 1024,
            max_blocked_streams: 16,
        });
        feed_encoder_stream(&mut dec, &encoded.encoder_stream).unwrap();
        let (_, n0) = varint::decode(&encoded.headers_frame).unwrap();
        let (len, n1) = varint::decode(&encoded.headers_frame[n0..]).unwrap();
        let section = &encoded.headers_frame[n0 + n1..n0 + n1 + len as usize];
        let (headers, ric) = decode_field_section(section, &dec).unwrap();
        assert_eq!(ric, encoded.ric);
        assert_eq!(headers.len(), 5);
    }

    #[test]
    fn blocked_streams_budget_limits_references_to_unacknowledged_entries() {
        let mut enc = QpackEncoder::awaiting_peer(4096);
        enc.apply_peer_settings(4096, 1);
        let first = encode_connect_request_with(&mut enc, "localhost", "/").unwrap();
        assert!(first.ric > 0, "one blocked stream is allowed");
        let inserts = enc.table().insert_count();
        // The budget is spent until the peer acknowledges: literals only.
        let second = encode_connect_request_with(&mut enc, "other", "/x").unwrap();
        assert_eq!(second.ric, 0);
        assert!(second.encoder_stream.is_empty());
        assert_eq!(enc.table().insert_count(), inserts);
        enc.note_peer_ici(inserts).unwrap();
        let third = encode_connect_request_with(&mut enc, "localhost", "/").unwrap();
        assert!(third.ric > 0 && third.ric <= inserts);
        assert!(
            third.encoder_stream.is_empty(),
            "acknowledged entries are reused"
        );
    }

    #[test]
    fn zero_blocked_streams_allow_only_acknowledged_references() {
        let mut enc = QpackEncoder::awaiting_peer(4096);
        enc.apply_peer_settings(4096, 0);
        let encoded = encode_connect_request_with(&mut enc, "localhost", "/").unwrap();
        assert_eq!(encoded.ric, 0);
        assert_eq!(enc.table().insert_count(), 0);
    }

    #[test]
    fn encode_connect_request_with_stays_literal_when_capacity_zero() {
        let mut enc = QpackEncoder::disabled();
        let encoded = encode_connect_request_with(&mut enc, "localhost", "/").unwrap();
        assert_eq!(encoded.ric, 0);
        assert!(encoded.encoder_stream.is_empty());
        assert_eq!(
            encoded.headers_frame,
            encode_connect_request("localhost", "/")
        );
    }

    #[test]
    fn dynamic_qpack_capacity_eviction() {
        // Capacity fits exactly one small entry (name+value+32).
        // "a"/"b" => 1+1+32 = 34 bytes.
        let mut table = DynamicTable::new(34);
        table.set_capacity(34).unwrap();
        table.insert("a".into(), "b".into()).unwrap();
        assert_eq!(table.len(), 1);
        assert_eq!(table.get_absolute(1), Some(("a", "b")));

        // Second insert of same size evicts the first.
        table.insert("c".into(), "d".into()).unwrap();
        assert_eq!(table.len(), 1);
        assert_eq!(table.get_absolute(1), None); // evicted
        assert_eq!(table.get_absolute(2), Some(("c", "d")));
        assert_eq!(table.insert_count(), 2);

        // Shrinking capacity to 0 empties the table.
        table.set_capacity(0).unwrap();
        assert!(table.is_empty());
        assert_eq!(table.size(), 0);
        assert_eq!(table.insert_count(), 2); // insert count is never decremented
    }

    #[test]
    fn encoder_refuses_to_evict_unacked_dynamic_entries() {
        let mut enc = QpackEncoder::new(34);
        enc.set_capacity_instruction(34).unwrap();
        enc.insert_literal_instruction("a", "b").unwrap();
        assert_eq!(enc.known_received_count(), 0);
        // Second insert would need to evict abs=1 before the peer ACKs it.
        assert_eq!(
            enc.insert_literal_instruction("c", "d"),
            Err(QpackError::Invalid)
        );
        enc.note_peer_ici(1).unwrap();
        enc.insert_literal_instruction("c", "d").unwrap();
        assert_eq!(enc.table().get_absolute(1), None);
        assert_eq!(enc.table().get_absolute(2), Some(("c", "d")));
    }

    #[test]
    fn dynamic_qpack_rejects_oob_and_empty_dynamic_index() {
        let dec = QpackDecoder::new(&QpackLocalSettings {
            max_table_capacity: 4096,
            max_blocked_streams: 16,
        });
        // RIC=0, Base=0, Indexed dynamic relative 0 → OOB on empty table.
        let section = [0x00u8, 0x00, 0x80];
        assert_eq!(
            decode_field_section(&section, &dec),
            Err(QpackError::Invalid)
        );

        // Direct table lookup OOB / empty.
        assert!(dec.table().is_empty());
        assert_eq!(dec.table().get_absolute(1), None);
        assert_eq!(dec.table().get_relative(0, 1), None);

        // Capacity larger than SETTINGS max is abuse.
        let mut table = DynamicTable::new(100);
        assert_eq!(table.set_capacity(101), Err(QpackError::Invalid));
    }

    #[test]
    fn dynamic_qpack_blocked_when_ric_exceeds_inserts() {
        let mut enc = QpackEncoder::new(4096);
        enc.set_capacity_instruction(4096).unwrap();
        enc.insert_literal_instruction("x", "y").unwrap();
        let section = enc.encode_indexed_newest_section().unwrap();

        // Decoder has not seen the insert yet → Blocked.
        let dec = QpackDecoder::new(&QpackLocalSettings {
            max_table_capacity: 4096,
            max_blocked_streams: 16,
        });
        assert_eq!(
            decode_field_section(&section, &dec),
            Err(QpackError::Blocked)
        );
    }

    #[test]
    fn connect_request_headers_roundtrip() {
        let f = encode_connect_request("example.com", "/chat");
        let (ft, n0) = varint::decode(&f).unwrap();
        assert_eq!(ft, frame::HEADERS);
        let rest = &f[n0..];
        let (len, n1) = varint::decode(rest).unwrap();
        let payload = &rest[n1..n1 + len as usize];
        let hdrs = decode_literal_headers(payload).unwrap();
        let get = |k: &str| hdrs.iter().find(|(n, _)| n == k).map(|(_, v)| v.as_ref());
        assert_eq!(get(":method"), Some("CONNECT"));
        assert_eq!(get(":protocol"), Some("webtransport"));
        assert_eq!(get(":authority"), Some("example.com"));
        assert_eq!(get(":path"), Some("/chat"));
    }

    /// Encode a Huffman string with the 1-bit Huffman flag + N-bit length prefix.
    fn huffman_string(prefix_pattern: u8, n: u8, s: &str) -> Vec<u8> {
        let mut encoded = Vec::new();
        httlib_huffman::encode(s.as_bytes(), &mut encoded).expect("huffman encode");
        let mut out = Vec::new();
        // set the Huffman bit at position (n) within the prefix byte
        let huff_bit = 1u8 << n;
        qpack_int(prefix_pattern | huff_bit, n, encoded.len() as u64, &mut out);
        out.extend_from_slice(&encoded);
        out
    }

    #[test]
    fn decode_chromium_style_connect_request() {
        // Mirror how Chromium encodes the WebTransport Extended CONNECT with
        // Required Insert Count = 0 (static table + literal field lines only).
        let mut payload = Vec::new();
        payload.push(0x00); // Required Insert Count = 0
        payload.push(0x00); // S bit + Delta Base = 0

        // :method CONNECT -> Indexed Field Line, static table index 15.
        // 1 T(=1) index(6) -> 0xC0 | 15
        payload.push(0xC0 | 15);

        // :protocol webtransport -> Literal Field Line With Literal Name,
        // Huffman-coded name (":protocol") + Huffman-coded value ("webtransport").
        // Pattern: 0 0 1 N(=0) H nameLen(3) -> base 0x20.
        payload.extend_from_slice(&huffman_string(0x20, 3, ":protocol"));
        payload.extend_from_slice(&huffman_string(0x00, 7, "webtransport"));

        // :scheme https -> Literal Field Line With Name Reference, static index 23.
        // Pattern: 0 1 N(=0) T(=1) index(4) -> 0x50 | 7 (idx 23 needs continuation).
        let mut name_ref_scheme = Vec::new();
        qpack_int(0x50, 4, 23, &mut name_ref_scheme);
        payload.extend_from_slice(&name_ref_scheme);
        payload.extend_from_slice(&huffman_string(0x00, 7, "https"));

        // :authority example.com -> Literal Field Line With Name Reference, static index 0.
        let mut name_ref_auth = Vec::new();
        qpack_int(0x50, 4, 0, &mut name_ref_auth);
        payload.extend_from_slice(&name_ref_auth);
        payload.extend_from_slice(&huffman_string(0x00, 7, "example.com"));

        // :path /chat -> Literal Field Line With Name Reference, static index 1.
        let mut name_ref_path = Vec::new();
        qpack_int(0x50, 4, 1, &mut name_ref_path);
        payload.extend_from_slice(&name_ref_path);
        payload.extend_from_slice(&huffman_string(0x00, 7, "/chat"));

        let hdrs = decode_literal_headers(&payload).expect("decode must consume all field lines");
        let get = |k: &str| hdrs.iter().find(|(n, _)| n == k).map(|(_, v)| v.as_ref());
        assert_eq!(get(":method"), Some("CONNECT"));
        assert_eq!(get(":protocol"), Some("webtransport"));
        assert_eq!(get(":scheme"), Some("https"));
        assert_eq!(get(":authority"), Some("example.com"));
        assert_eq!(get(":path"), Some("/chat"));
    }

    #[test]
    fn connect_response_status_200() {
        let f = encode_connect_response_ok();
        let (_t, n0) = varint::decode(&f).unwrap();
        let rest = &f[n0..];
        let (len, n1) = varint::decode(rest).unwrap();
        let hdrs = decode_literal_headers(&rest[n1..n1 + len as usize]).unwrap();
        assert_eq!(hdrs.iter().find(|(n, _)| n == ":status").unwrap().1, "200");
    }

    #[test]
    fn datagram_quarter_id_roundtrip() {
        let wrapped = wrap_datagram(0, b"hello");
        let (qsid, payload) = unwrap_datagram(&wrapped).unwrap();
        assert_eq!(qsid, 0);
        assert_eq!(payload, b"hello");

        let wrapped = wrap_datagram(8, b"x"); // stream 8 -> qsid 2
        let (qsid, _) = unwrap_datagram(&wrapped).unwrap();
        assert_eq!(qsid, 2);
    }

    #[test]
    fn datagram_prefix_len_matches_wrap() {
        // Both raw varint boundaries and the session ids (stream ids, always a
        // multiple of 4) that straddle them once quartered.
        let cases = [
            0u64,
            63,
            64,
            16383,
            16384,
            (1 << 30) - 1,
            1 << 30,
            252,
            256,
            65532,
            65536,
            4 * ((1u64 << 30) - 1),
            4u64 << 30,
        ];
        for sid in cases {
            assert_eq!(
                datagram_prefix_len(sid),
                wrap_datagram(sid, &[]).len(),
                "session id {sid}"
            );
        }
    }

    #[test]
    fn qpack_int_decode_rejects_overlong_varint_without_panicking() {
        // Prefix all-ones (needs continuation) followed by many 0x80
        // continuation bytes: the pre-fix code shifted by m >= 64 (UB/panic in
        // debug, wrap in release). Must return None, never panic.
        let mut buf = vec![0xffu8]; // n=8 prefix, first == max -> continue
        buf.extend(std::iter::repeat_n(0x80, 20)); // continuation bytes
        buf.push(0x7f); // final byte, high bit clear
        assert_eq!(qpack_int_decode(&buf, 8), None);
    }

    #[test]
    fn qpack_int_decode_still_decodes_small_and_boundary_values() {
        // Single-byte value below the prefix max.
        assert_eq!(qpack_int_decode(&[5], 8), Some((5, 1)));
        // max prefix (255) + one continuation byte (0) => value 255.
        assert_eq!(qpack_int_decode(&[0xff, 0x00], 8), Some((255, 2)));
        // 255 + (1 << 0) = 256.
        assert_eq!(qpack_int_decode(&[0xff, 0x01], 8), Some((256, 2)));
    }

    #[test]
    fn insert_with_ack_floor_refuses_oversized_and_overflow() {
        let mut table = DynamicTable::new(68);
        table.set_capacity(34).unwrap();
        table.insert("a".into(), "b".into()).unwrap();
        // Second same-size insert would evict abs=1; floor 0 refuses.
        assert_eq!(
            table.insert_with_ack_floor("c".into(), "d".into(), Some(0)),
            Err(QpackError::Invalid)
        );
        // Entry larger than capacity with floor blocking eviction.
        assert_eq!(
            table.insert_with_ack_floor("too".into(), "big-for-cap".into(), Some(0)),
            Err(QpackError::Invalid)
        );
        // Empty + oversized is an encoder error (not Ok-after-clear).
        let mut empty = DynamicTable::new(10);
        empty.set_capacity(10).unwrap();
        assert_eq!(
            empty.insert_with_ack_floor("abcdefghij".into(), "klmnopqrst".into(), None),
            Err(QpackError::Invalid)
        );
        assert!(empty.is_empty());
    }

    #[test]
    fn decode_field_section_post_base_and_s_bit_prefix() {
        let mut enc = QpackEncoder::new(4096);
        let mut dec = QpackDecoder::new(&QpackLocalSettings {
            max_table_capacity: 4096,
            max_blocked_streams: 16,
        });
        let mut stream = enc.set_capacity_instruction(4096).unwrap();
        stream.extend(enc.insert_literal_instruction("n1", "v1").unwrap());
        stream.extend(enc.insert_literal_instruction("n2", "v2").unwrap());
        feed_encoder_stream(&mut dec, &stream).unwrap();
        assert_eq!(dec.table().insert_count(), 2);

        // RIC=2, Base=1 (S=1, delta = ric-base-1 = 0), then post-base indexed 0 → abs 2.
        let mut section = Vec::new();
        encode_field_section_prefix(2, 1, 4096, &mut section).unwrap();
        qpack_int(0x10, 4, 0, &mut section); // post-base indexed
        let (hdrs, ric) = decode_field_section(&section, &dec).unwrap();
        assert_eq!(ric, 2);
        assert_eq!(hdrs, vec![("n2".into(), "v2".into())]);

        // Post-base literal name reference + value.
        let mut section2 = Vec::new();
        encode_field_section_prefix(2, 1, 4096, &mut section2).unwrap();
        qpack_int(0x00, 3, 0, &mut section2); // post-base name ref → n2
        qpack_int(0x00, 7, 2, &mut section2); // value len 2, no huffman
        section2.extend_from_slice(b"zz");
        let (hdrs2, _) = decode_field_section(&section2, &dec).unwrap();
        assert_eq!(hdrs2, vec![("n2".into(), "zz".into())]);

        // Literal name-ref dynamic: base=2, relative 1 → abs = 2-1 = 1 → n1.
        // (Under the RFC-correct `abs = Base - rel`; relative 0 would name n2.)
        let mut section3 = Vec::new();
        encode_field_section_prefix(2, 2, 4096, &mut section3).unwrap();
        qpack_int(0x40, 4, 1, &mut section3);
        qpack_int(0x00, 7, 1, &mut section3);
        section3.push(b'x');
        let (hdrs3, _) = decode_field_section(&section3, &dec).unwrap();
        assert_eq!(hdrs3, vec![("n1".into(), "x".into())]);

        assert_eq!(encode_required_insert_count(0, 0), Some(0));
        assert_eq!(encode_required_insert_count(1, 0), None);
        assert_eq!(encode_required_insert_count(1, 31), None);
    }

    #[test]
    fn encode_with_scratch_leaves_encoder_unchanged_on_err() {
        // Capacity too small for ":status" + long value under KRC floor 0.
        let mut enc = QpackEncoder::new(20);
        let _ = enc.set_capacity_instruction(20);
        // Force known_received_count=0 so eviction of any insert is refused.
        let before_ic = enc.table.insert_count();
        let before_cap = enc.table.max_capacity();
        let result = encode_connect_request_with(
            &mut enc,
            "this-authority-is-definitely-too-long-for-twenty-byte-table",
            "/also-a-long-path-that-cannot-fit",
        );
        assert!(
            result.is_err(),
            "expected encode failure under tiny capacity"
        );
        assert_eq!(enc.table.insert_count(), before_ic);
        assert_eq!(enc.table.max_capacity(), before_cap);
    }

    /// RFC 9204 Appendix B — the normative encode/decode examples, driven byte
    /// for byte through the real encoder-stream and field-section decoders.
    ///
    /// These vectors come from a *real RFC encoder*: the absolute indexes on the
    /// wire assume the RFC's from-0 numbering, and the field sections mix
    /// relative, post-base, and static references. They only decode to the RFC's
    /// annotated header values if relative indexing resolves `abs = Base - rel`
    /// (this table is 1-based, so the RFC's `Base - rel - 1` loses its `- 1`).
    /// Under the previous off-by-one (`Base - rel - 1`) the B.4 §Stream 8 lines
    /// resolve one entry too old — its `:authority` line decodes as
    /// `custom-key=custom-value` — so this is a genuine discriminator, not a
    /// symmetric round-trip. Advertised capacity is 220, per the examples.
    #[test]
    fn rfc9204_appendix_b_vectors() {
        // B.1 — Literal Field Line with Name Reference (static only, no table).
        // 0000 | RIC=0, Base=0 ; 51 0b "/index.html" | static idx 1 (:path).
        let mut b1 = vec![0x00, 0x00, 0x51, 0x0b];
        b1.extend_from_slice(b"/index.html");
        assert_eq!(
            decode_literal_headers(&b1).unwrap(),
            vec![(":path".into(), "/index.html".into())]
        );

        // Decoder with the advertised 220-byte capacity from the examples.
        let mut dec = QpackDecoder::new(&QpackLocalSettings {
            max_table_capacity: 220,
            max_blocked_streams: 16,
        });

        // B.2 — Encoder stream: Set Capacity=220, then two Insert With Name
        // Reference (static idx 0 :authority, idx 1 :path).
        let mut enc_stream = vec![0x3f, 0xbd, 0x01, 0xc0, 0x0f];
        enc_stream.extend_from_slice(b"www.example.com");
        enc_stream.extend_from_slice(&[0xc1, 0x0c]);
        enc_stream.extend_from_slice(b"/sample/path");
        assert_eq!(
            feed_encoder_stream(&mut dec, &enc_stream).unwrap(),
            enc_stream.len()
        );
        assert_eq!(dec.table().insert_count(), 2);
        // RFC abs 0/1 → this table's 1-based abs 1/2.
        assert_eq!(
            dec.table().get_absolute(1),
            Some((":authority", "www.example.com"))
        );
        assert_eq!(dec.table().get_absolute(2), Some((":path", "/sample/path")));
        assert_eq!(dec.table().size(), 106);

        // B.2 — Stream 4 field section: RIC=2, Base=0, two post-base indexed
        // lines (post 0 → abs 1, post 1 → abs 2). Exercises post-base indexing.
        let b2_section = [0x03, 0x81, 0x10, 0x11];
        let (b2_hdrs, b2_ric) = decode_field_section(&b2_section, &dec).unwrap();
        assert_eq!(b2_ric, 2);
        assert_eq!(
            b2_hdrs,
            vec![
                (":authority".into(), "www.example.com".into()),
                (":path".into(), "/sample/path".into()),
            ]
        );

        // B.3 — Encoder stream: Insert With Literal Name (custom-key=custom-value).
        let mut b3_stream = vec![0x4a];
        b3_stream.extend_from_slice(b"custom-key");
        b3_stream.push(0x0c);
        b3_stream.extend_from_slice(b"custom-value");
        assert_eq!(
            feed_encoder_stream(&mut dec, &b3_stream).unwrap(),
            b3_stream.len()
        );
        assert_eq!(dec.table().insert_count(), 3);
        assert_eq!(
            dec.table().get_absolute(3),
            Some(("custom-key", "custom-value"))
        );
        assert_eq!(dec.table().size(), 160);

        // B.4 — Encoder stream: Duplicate (relative index 2 → abs 0 → :authority).
        assert_eq!(feed_encoder_stream(&mut dec, &[0x02]).unwrap(), 1);
        assert_eq!(dec.table().insert_count(), 4);
        assert_eq!(
            dec.table().get_absolute(4),
            Some((":authority", "www.example.com"))
        );
        assert_eq!(dec.table().size(), 217);

        // B.4 — Stream 8 field section: RIC=4, Base=4. Dynamic relative 0 → abs 4
        // (:authority), static idx 1 (:path=/), dynamic relative 1 → abs 3
        // (custom-key). THE discriminator: the off-by-one decodes line 1 as
        // custom-key=custom-value and line 3 as :path=/sample/path.
        let b4_section = [0x05, 0x00, 0x80, 0xc1, 0x81];
        let (b4_hdrs, b4_ric) = decode_field_section(&b4_section, &dec).unwrap();
        assert_eq!(b4_ric, 4);
        assert_eq!(
            b4_hdrs,
            vec![
                (":authority".into(), "www.example.com".into()),
                (":path".into(), "/".into()),
                ("custom-key".into(), "custom-value".into()),
            ]
        );

        // B.5 — Encoder stream: Insert With Name Reference (dynamic relative 1 →
        // abs 2 custom-key), value custom-value2. Overflows 220 → evicts abs 1.
        let mut b5_stream = vec![0x81, 0x0d];
        b5_stream.extend_from_slice(b"custom-value2");
        assert_eq!(
            feed_encoder_stream(&mut dec, &b5_stream).unwrap(),
            b5_stream.len()
        );
        assert_eq!(dec.table().insert_count(), 5);
        assert_eq!(dec.table().get_absolute(1), None); // oldest evicted
        assert_eq!(dec.table().get_absolute(2), Some((":path", "/sample/path")));
        assert_eq!(
            dec.table().get_absolute(5),
            Some(("custom-key", "custom-value2"))
        );
        assert_eq!(dec.table().size(), 215);
    }

    /// wasm encode → wasm decode still round-trips after moving the emitted Base
    /// to the RFC value (insert_count, not insert_count + 1). Also asserts the
    /// field-section prefix now carries Delta Base = 0 (Base == RIC), the base a
    /// conforming RFC peer emits when every reference is a relative index.
    #[test]
    fn wasm_dynamic_qpack_roundtrip_after_rfc_base() {
        let mut enc = QpackEncoder::new(4096);
        let mut dec = QpackDecoder::new(&QpackLocalSettings {
            max_table_capacity: 4096,
            max_blocked_streams: 16,
        });

        let encoded = encode_connect_request_with(&mut enc, "example.com", "/chat").unwrap();
        let n = feed_encoder_stream(&mut dec, &encoded.encoder_stream).unwrap();
        assert_eq!(n, encoded.encoder_stream.len());

        // Strip the H3 HEADERS frame wrapper.
        let (ft, n0) = varint::decode(&encoded.headers_frame).unwrap();
        assert_eq!(ft, frame::HEADERS);
        let rest = &encoded.headers_frame[n0..];
        let (len, n1) = varint::decode(rest).unwrap();
        let section = &rest[n1..n1 + len as usize];

        // Prefix: encoded RIC then Delta Base. S=0 and Delta Base=0 ⇔ Base=RIC.
        let (_enc_ric, nr) = qpack_int_decode(section, 8).unwrap();
        let (delta_base, _nb) = qpack_int_decode(&section[nr..], 7).unwrap();
        assert_eq!(section[nr] & 0x80, 0, "S bit must be 0 (Base >= RIC)");
        assert_eq!(delta_base, 0, "Base must equal RIC (insert_count)");

        let (hdrs, ric) = decode_field_section(section, &dec).unwrap();
        assert_eq!(ric, encoded.ric);
        assert_eq!(ric, dec.table().insert_count());
        let get = |k: &str| hdrs.iter().find(|(n, _)| n == k).map(|(_, v)| v.as_ref());
        assert_eq!(get(":method"), Some("CONNECT"));
        assert_eq!(get(":protocol"), Some("webtransport"));
        assert_eq!(get(":authority"), Some("example.com"));
        assert_eq!(get(":path"), Some("/chat"));
    }

    /// RFC 9204 §4.5.1.1 — the Required Insert Count is encoded modulo
    /// `2 * MaxEntries`, so the decoder has to unwrap values that land above
    /// the current maximum and reject those outside the representable window.
    #[test]
    fn required_insert_count_unwraps_within_the_window_and_rejects_outside_it() {
        // max_capacity 64 ⇒ MaxEntries 2, FullRange 4.
        let cap = 64;

        // 8 inserts ⇒ MaxValue 10, MaxWrapped 8. Encoded 4 is RIC 7 wrapped.
        assert_eq!(encode_required_insert_count(7, cap), Some(4));
        assert_eq!(decode_required_insert_count(4, cap, 8), Ok(7));

        // Encoded 6 would unwrap to 13, beyond MaxValue + MaxEntries (12).
        assert_eq!(
            decode_required_insert_count(6, cap, 8),
            Err(QpackError::Invalid)
        );

        // With no inserts, encoded 1 unwraps to 0 — an encoded RIC of 0 is
        // spelled as the literal 0, so a non-zero encoding must never mean it.
        assert_eq!(
            decode_required_insert_count(1, cap, 0),
            Err(QpackError::Invalid)
        );

        // A zero encoding stays a literal-only section.
        assert_eq!(decode_required_insert_count(0, cap, 8), Ok(0));
    }

    /// RFC 9204 §4.4 — a decoder-stream instruction split across TCP-ish
    /// boundaries must be left unconsumed rather than half-applied, for every
    /// one of the three instruction shapes.
    #[test]
    fn decoder_stream_leaves_truncated_instructions_unconsumed() {
        // Stream Cancellation (01) is parsed and consumed like the others.
        let (consumed, ici, acks) = feed_decoder_stream(&[0x45]).expect("stream cancellation");
        assert_eq!(consumed, 1);
        assert_eq!(ici, 0);
        assert!(acks.is_empty(), "cancellation is not a section ack");

        // Section Acknowledgement (1) with a continuation byte missing.
        let (consumed, ici, acks) = feed_decoder_stream(&[0xff]).expect("truncated ack");
        assert_eq!(consumed, 0, "a partial section ack must not be consumed");
        assert_eq!(ici, 0);
        assert!(acks.is_empty());

        // Stream Cancellation (01) with a continuation byte missing.
        let (consumed, _ici, _acks) = feed_decoder_stream(&[0x7f]).expect("truncated cancel");
        assert_eq!(consumed, 0);

        // Insert Count Increment (00) with a continuation byte missing.
        let (consumed, ici, _acks) = feed_decoder_stream(&[0x3f]).expect("truncated ici");
        assert_eq!(consumed, 0);
        assert_eq!(ici, 0, "a partial increment must not be applied");

        // A complete instruction ahead of a partial one is still consumed.
        let (consumed, ici, acks) = feed_decoder_stream(&[0x81, 0x3f]).expect("mixed");
        assert_eq!(consumed, 1);
        assert_eq!(acks, vec![1]);
        assert_eq!(ici, 0);
    }

    /// RFC 9204 §3.2.2 — the encoder must not evict entries the peer has not
    /// acknowledged, and once acked the evicted absolute index stops resolving.
    #[test]
    fn encoder_evicts_only_acknowledged_entries_and_drops_their_indexes() {
        // Three 34-byte entries do not fit in 96 bytes; the third needs an evict.
        let mut enc = QpackEncoder::new(96);
        enc.set_capacity_instruction(96).expect("capacity");
        assert_eq!(enc.table().capacity(), 96);
        enc.insert_literal_instruction("a", "1").expect("first");
        enc.insert_literal_instruction("b", "2").expect("second");

        assert_eq!(
            enc.insert_literal_instruction("c", "3"),
            Err(QpackError::Invalid),
            "evicting an unacknowledged entry would desync the peer"
        );
        assert_eq!(enc.known_received_count(), 0);

        enc.note_section_ack(2);
        assert_eq!(enc.known_received_count(), 2);
        enc.insert_literal_instruction("c", "3").expect("after ack");

        assert!(
            enc.table().get_absolute(1).is_none(),
            "the evicted entry must stop resolving"
        );
        assert_eq!(enc.table().get_absolute(2), Some(("b", "2")));

        // Lookup skips the evicted index and matches on name *and* value.
        assert_eq!(enc.find_absolute("b", "2"), Some(2));
        assert_eq!(
            enc.find_absolute("b", "9"),
            None,
            "a same-name different-value entry is not a hit"
        );
        assert_eq!(enc.find_absolute("zzz", "1"), None);
    }

    /// An encoder with nothing inserted has no newest entry to reference, so it
    /// must fall back to literals instead of emitting a dangling index.
    #[test]
    fn indexed_newest_section_is_none_before_any_insert() {
        assert!(QpackEncoder::disabled()
            .encode_indexed_newest_section()
            .is_none());
        assert!(QpackEncoder::new(4096)
            .encode_indexed_newest_section()
            .is_none());
    }

    /// The decoder table is bounded by our advertised SETTINGS capacity, and
    /// the acknowledged-insert counter tracks what we told the peer.
    #[test]
    fn decoder_table_capacity_is_bounded_by_advertised_settings() {
        let mut dec = QpackDecoder::new(&QpackLocalSettings {
            max_table_capacity: 4096,
            max_blocked_streams: 2,
        });
        assert_eq!(dec.known_received_count(), 0);
        dec.note_insert_count_increment(2);
        assert_eq!(dec.known_received_count(), 2);

        dec.table_mut().set_capacity(64).expect("within advertised");
        assert_eq!(dec.table().capacity(), 64);
        assert_eq!(
            dec.table_mut().set_capacity(8192),
            Err(QpackError::Invalid),
            "capacity above SETTINGS_QPACK_MAX_TABLE_CAPACITY must be refused"
        );
    }

    /// RFC 9204 §4.5.1.1 vectors: capacity 64 gives MaxEntries 2 and FullRange 4.
    #[test]
    fn required_insert_count_follows_the_rfc_algorithm() {
        let cap = 64;
        // 8 inserts: MaxValue 10, MaxWrapped 8.
        for (encoded, expected) in [(1, 8), (2, 9), (3, 10), (4, 7)] {
            assert_eq!(
                decode_required_insert_count(encoded, cap, 8),
                Ok(expected),
                "encoded {encoded}"
            );
        }
        // Encoded above FullRange is an error even when the sum would fit.
        assert_eq!(
            decode_required_insert_count(6, cap, 8),
            Err(QpackError::Invalid)
        );
        // The old check let this through as Ok(1).
        assert_eq!(
            decode_required_insert_count(6, 64, 1),
            Err(QpackError::Invalid)
        );
        // Zero stays zero; a non-zero encoding that unwraps to zero is invalid.
        assert_eq!(decode_required_insert_count(0, cap, 8), Ok(0));
        assert_eq!(
            decode_required_insert_count(1, cap, 0),
            Err(QpackError::Invalid)
        );
        // No table at all: nothing but a zero encoding is representable.
        assert_eq!(decode_required_insert_count(0, 0, 0), Ok(0));
        assert_eq!(
            decode_required_insert_count(1, 0, 0),
            Err(QpackError::Invalid)
        );
        // Extreme inputs never overflow.
        assert!(decode_required_insert_count(u64::MAX, cap, u64::MAX).is_err());
        assert!(decode_required_insert_count(1, usize::MAX, u64::MAX).is_err());
    }

    /// An insert that has not arrived yet is a legitimate reference: the
    /// decoder must report it as blocked, not as a malformed section.
    #[test]
    fn required_insert_count_just_beyond_received_inserts_is_decodable() {
        // Capacity 4096: MaxEntries 128, FullRange 256; 130 inserts received.
        let cap = 4096;
        assert_eq!(encode_required_insert_count(131, cap), Some(132));
        assert_eq!(decode_required_insert_count(132, cap, 130), Ok(131));
        assert_eq!(encode_required_insert_count(130, cap), Some(131));
        assert_eq!(decode_required_insert_count(131, cap, 130), Ok(130));
        // The window is (total - MaxEntries, total + MaxEntries].
        assert_eq!(decode_required_insert_count(1, cap, 130), Ok(256));
        assert_eq!(decode_required_insert_count(3, cap, 130), Ok(258));
    }

    #[test]
    fn required_insert_count_round_trips_across_the_valid_window() {
        for max_entries in 1u64..=12 {
            let cap = (max_entries * 32) as usize;
            for total in 0u64..=40 {
                // Exactly FullRange values are unambiguous: (total - MaxEntries, total + MaxEntries].
                let low = (total.saturating_sub(max_entries) + 1).max(1);
                for ric in low..=total + max_entries {
                    let encoded = encode_required_insert_count(ric, cap).unwrap();
                    assert_eq!(
                        decode_required_insert_count(encoded, cap, total),
                        Ok(ric),
                        "max_entries {max_entries} total {total} ric {ric}"
                    );
                }
            }
        }
    }

    fn decoder_with_inserts(count: u64) -> QpackDecoder {
        let mut dec = qpack_test_decoder();
        dec.table_mut().set_capacity(4096).unwrap();
        for i in 0..count {
            dec.table_mut()
                .insert(format!("n{i}"), "v".to_string())
                .unwrap();
        }
        dec
    }

    #[test]
    fn field_section_referencing_a_future_insert_is_blocked_not_invalid() {
        let dec = decoder_with_inserts(130);
        // RIC 131 encodes as 132; Base = RIC; no field lines needed.
        assert_eq!(
            decode_field_section(&[132, 0x00, 0x80], &dec),
            Err(QpackError::Blocked)
        );
        // RIC 130 (all received) resolves; relative index 0 is the newest insert.
        let (fields, ric) = decode_field_section(&[131, 0x00, 0x80], &dec).unwrap();
        assert_eq!(ric, 130);
        assert_eq!(fields, vec![("n129".into(), "v".into())]);
        // An encoding above FullRange is malformed.
        assert_eq!(
            decode_field_section(&[0xff, 0x02, 0x00, 0x80], &dec),
            Err(QpackError::Invalid)
        );
    }

    #[test]
    fn field_section_cannot_reference_entries_beyond_its_required_insert_count() {
        let dec = decoder_with_inserts(2);
        // RIC 1 (encoded 2), Base 2: relative 0 is absolute 2 > RIC.
        assert_eq!(
            decode_field_section(&[2, 0x01, 0x80], &dec),
            Err(QpackError::Invalid)
        );
        // RIC 1, Base 1 (S=0, delta 0): post-base index 0 is absolute 2 > RIC.
        assert_eq!(
            decode_field_section(&[2, 0x00, 0x10], &dec),
            Err(QpackError::Invalid)
        );
        // Post-base name reference is bounded the same way (0000 N index(3)).
        assert_eq!(
            decode_field_section(&[2, 0x00, 0x00, 0x00], &dec),
            Err(QpackError::Invalid)
        );
        // Within bounds: RIC 1, Base 1, relative 0 is absolute 1.
        let (fields, ric) = decode_field_section(&[2, 0x00, 0x80], &dec).unwrap();
        assert_eq!(ric, 1);
        assert_eq!(fields, vec![("n0".into(), "v".into())]);
        // RIC 2, Base 1 (S=1 delta 0 => base = ric - 1), post-base 0 is absolute 2.
        let (fields, _) = decode_field_section(&[3, 0x80, 0x10], &dec).unwrap();
        assert_eq!(fields, vec![("n1".into(), "v".into())]);
    }

    fn string_literal(huffman: bool, bytes: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        qpack_int(
            if huffman { 0x80 } else { 0 },
            7,
            bytes.len() as u64,
            &mut out,
        );
        out.extend_from_slice(bytes);
        out
    }

    fn huffman_bytes(plain: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        httlib_huffman::encode(plain, &mut out).unwrap();
        out
    }

    fn insert_literal_name_wire(name: &[u8], name_huffman: bool, value: Vec<u8>) -> Vec<u8> {
        let mut out = Vec::new();
        qpack_int(
            if name_huffman { 0x60 } else { 0x40 },
            5,
            name.len() as u64,
            &mut out,
        );
        out.extend_from_slice(name);
        out.extend(value);
        out
    }

    fn insert_name_ref_wire(static_table: bool, index: u64, value: Vec<u8>) -> Vec<u8> {
        let mut out = Vec::new();
        qpack_int(if static_table { 0xc0 } else { 0x80 }, 6, index, &mut out);
        out.extend(value);
        out
    }

    /// Bytes that start an integer at `first` (prefix all ones) and then keep
    /// asking for more than a u64 can hold.
    fn overlong_int(first: u8) -> Vec<u8> {
        let mut out = vec![first];
        out.extend(std::iter::repeat_n(0x80, 12));
        out
    }

    #[test]
    fn invalid_value_bytes_on_the_encoder_stream_are_errors() {
        // 0xff x4 spells the EOS symbol: not valid Huffman.
        let bad_huffman = string_literal(true, &[0xff, 0xff, 0xff, 0xff]);
        let bad_utf8 = string_literal(false, &[0xff, 0xfe]);
        for value in [bad_huffman, bad_utf8] {
            let mut dec = qpack_test_decoder();
            dec.table_mut().set_capacity(4096).unwrap();
            let wire = insert_name_ref_wire(true, 1, value.clone());
            assert_eq!(
                feed_encoder_stream(&mut dec, &wire),
                Err(QpackError::Invalid)
            );
            let wire = insert_literal_name_wire(b"a", false, value.clone());
            assert_eq!(
                feed_encoder_stream(&mut dec, &wire),
                Err(QpackError::Invalid)
            );
            // A dynamic-table name reference reads the value the same way.
            dec.table_mut().insert("x".into(), "y".into()).unwrap();
            let wire = insert_name_ref_wire(false, 1, value);
            assert_eq!(
                feed_encoder_stream(&mut dec, &wire),
                Err(QpackError::Invalid)
            );
        }
        // An invalid name was already an error and stays one.
        let mut dec = qpack_test_decoder();
        dec.table_mut().set_capacity(4096).unwrap();
        let wire =
            insert_literal_name_wire(&[0xff, 0xff, 0xff, 0xff], true, string_literal(false, b"v"));
        assert_eq!(
            feed_encoder_stream(&mut dec, &wire),
            Err(QpackError::Invalid)
        );
    }

    #[test]
    fn overflowing_integers_are_invalid_not_incomplete() {
        // The tenth byte sits at shift 63 and may only carry one bit.
        let mut high_bits = vec![0x3f];
        high_bits.extend(std::iter::repeat_n(0xff, 9));
        high_bits.push(0x7f);
        assert_eq!(qpack_int_parse(&high_bits, 6), Err(QpackError::Invalid));
        assert_eq!(qpack_int_decode(&high_bits, 6), None);
        // Endless continuation bytes never become "incomplete".
        assert_eq!(
            qpack_int_parse(&overlong_int(0x3f), 6),
            Err(QpackError::Invalid)
        );
        // A genuinely short continuation run is incomplete.
        assert_eq!(qpack_int_parse(&[0x3f, 0x80, 0x80], 6), Ok(None));
        assert_eq!(qpack_int_parse(&[], 6), Ok(None));
        // The largest representable value still decodes.
        let mut max = Vec::new();
        qpack_int(0x00, 6, u64::MAX, &mut max);
        assert_eq!(qpack_int_parse(&max, 6), Ok(Some((u64::MAX, max.len()))));
    }

    #[test]
    fn overlong_integers_on_the_encoder_stream_are_errors() {
        // Set Capacity, Duplicate, Name Reference index, Literal Name length,
        // and the value length of both insert forms.
        let mut cases = vec![
            overlong_int(0x3f),
            overlong_int(0x1f),
            overlong_int(0xff),
            overlong_int(0x5f),
        ];
        let mut value_len = vec![0xc1];
        value_len.extend(overlong_int(0x7f));
        cases.push(value_len);
        let mut literal_value_len = vec![0x41, b'a'];
        literal_value_len.extend(overlong_int(0x7f));
        cases.push(literal_value_len);
        for wire in cases {
            let mut dec = qpack_test_decoder();
            assert_eq!(
                feed_encoder_stream(&mut dec, &wire),
                Err(QpackError::Invalid),
                "{wire:02x?}"
            );
        }
    }

    #[test]
    fn overlong_integers_on_the_decoder_stream_are_errors() {
        for first in [0xff, 0x7f, 0x3f] {
            assert_eq!(
                feed_decoder_stream(&overlong_int(first)),
                Err(QpackError::Invalid),
                "{first:#x}"
            );
        }
        // A complete instruction ahead of the bad one does not hide it.
        let mut wire = vec![0x81];
        wire.extend(overlong_int(0x3f));
        assert_eq!(feed_decoder_stream(&wire), Err(QpackError::Invalid));
    }

    #[test]
    fn zero_insert_count_increment_is_a_decoder_stream_error() {
        // RFC 9204 §4.4.3: an increment of zero is a connection error.
        assert_eq!(feed_decoder_stream(&[0x00]), Err(QpackError::Invalid));
        assert_eq!(feed_decoder_stream(&[0x81, 0x00]), Err(QpackError::Invalid));
        assert_eq!(feed_decoder_stream(&[0x01]).unwrap(), (1, 1, vec![]));
    }

    fn table_snapshot(dec: &QpackDecoder) -> (u64, usize, Vec<(String, String)>) {
        let t = dec.table();
        let entries = (1..=t.insert_count())
            .filter_map(|abs| t.get_absolute(abs))
            .map(|(n, v)| (n.to_string(), v.to_string()))
            .collect();
        (t.insert_count(), t.capacity(), entries)
    }

    /// Every instruction type, fed one byte at a time, stays unconsumed until
    /// its last byte arrives and then ends in the state a whole feed produces.
    #[test]
    fn valid_instructions_fed_byte_by_byte_match_a_whole_feed() {
        let mut capacity = Vec::new();
        qpack_int(0x20, 5, 4096, &mut capacity);
        let long_value = vec![b'z'; 200];
        let instructions: Vec<Vec<u8>> = vec![
            capacity,
            insert_name_ref_wire(true, 1, string_literal(false, b"/index")),
            insert_name_ref_wire(
                true,
                1,
                string_literal(true, &huffman_bytes(b"www.example.com")),
            ),
            insert_literal_name_wire(b"x-name", false, string_literal(false, b"value")),
            insert_literal_name_wire(
                &huffman_bytes(b"custom-key"),
                true,
                string_literal(true, &huffman_bytes(b"custom-value")),
            ),
            insert_literal_name_wire(b"x-long", false, string_literal(false, &long_value)),
            insert_name_ref_wire(false, 1, string_literal(false, b"dynamic-ref")),
            // Duplicate of the newest entry.
            vec![0x00],
        ];
        let whole: Vec<u8> = instructions.iter().flatten().copied().collect();
        let mut expected = qpack_test_decoder();
        assert_eq!(feed_encoder_stream(&mut expected, &whole), Ok(whole.len()));
        assert!(expected.table().insert_count() >= 6);

        let mut dec = qpack_test_decoder();
        for instruction in &instructions {
            let mut pending = Vec::new();
            for (i, byte) in instruction.iter().enumerate() {
                pending.push(*byte);
                let consumed = feed_encoder_stream(&mut dec, &pending).unwrap();
                if i + 1 < instruction.len() {
                    assert_eq!(consumed, 0, "{instruction:02x?} prefix {}", i + 1);
                } else {
                    assert_eq!(consumed, instruction.len());
                }
            }
        }
        assert_eq!(table_snapshot(&dec), table_snapshot(&expected));
    }

    #[test]
    fn decoder_stream_instructions_fed_byte_by_byte_match_a_whole_feed() {
        let mut ack = Vec::new();
        qpack_int(0x80, 7, 1000, &mut ack);
        let mut cancel = Vec::new();
        qpack_int(0x40, 6, 1000, &mut cancel);
        let mut ici = Vec::new();
        qpack_int(0x00, 6, 1000, &mut ici);
        for instruction in [ack, cancel, ici] {
            let whole = feed_decoder_stream(&instruction).unwrap();
            assert_eq!(whole.0, instruction.len());
            for cut in 1..instruction.len() {
                assert_eq!(feed_decoder_stream(&instruction[..cut]).unwrap().0, 0);
            }
        }
    }

    /// A large Huffman name must not be decoded again for every packet that
    /// extends the still-incomplete instruction after it.
    #[test]
    fn incomplete_instructions_are_not_huffman_decoded() {
        let name = huffman_bytes(&vec![b'a'; 2000]);
        let value = string_literal(true, &huffman_bytes(b"value"));
        let wire = insert_literal_name_wire(&name, true, value.clone());
        let mut dec = qpack_test_decoder();
        dec.table_mut().set_capacity(4096).unwrap();
        HUFFMAN_DECODES.with(|c| c.set(0));
        // Everything except the last byte of the value, fed in packets.
        let mut sent = 0usize;
        for chunk in wire[..wire.len() - 1].chunks(97) {
            sent += chunk.len();
            assert_eq!(feed_encoder_stream(&mut dec, &wire[..sent]), Ok(0));
        }
        assert_eq!(HUFFMAN_DECODES.with(|c| c.get()), 0);
        assert_eq!(feed_encoder_stream(&mut dec, &wire), Ok(wire.len()));
        assert_eq!(
            HUFFMAN_DECODES.with(|c| c.get()),
            2,
            "name and value once each"
        );
    }
}
