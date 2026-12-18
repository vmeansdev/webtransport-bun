//! QPACK dynamic encoder state and table management.

use super::*;
use std::collections::HashMap;

/// Each outstanding positive-RIC section needs to retain its references until
/// the peer acknowledges the section or cancels the stream. Bound these even
/// when all referenced inserts are already known to the peer.
pub(super) const MAX_OUTSTANDING_SECTIONS: usize = 128;

#[derive(Debug, Clone)]
pub(super) struct SectionReferences {
    pub(super) first: u64,
    pub(super) ric: u64,
}

/// Encoder-side dynamic table + helpers to emit encoder-stream inserts.
/// Outbound HEADERS use literals while the effective capacity is 0 (the RFC 9204
/// default, and what the endpoint uses until the peer's SETTINGS arrive).
#[derive(Debug, Clone)]
pub struct QpackEncoder {
    pub(super) table: DynamicTable,
    /// Inserts the peer has acknowledged via decoder-stream ICI / section acks.
    pub(super) known_received_count: u64,
    /// Our own policy ceiling for the table (the locally configured capacity).
    pub(super) local_max_capacity: usize,
    /// The peer's SETTINGS_QPACK_MAX_TABLE_CAPACITY: the decoder's real maximum,
    /// from which Required Insert Count is encoded (RFC 9204 §4.5.1.1).
    pub(super) peer_max_capacity: usize,
    /// The peer's SETTINGS_QPACK_BLOCKED_STREAMS.
    pub(super) peer_blocked_streams: u64,
    /// At most one unacknowledged dynamic section per stream. Subsequent
    /// sections on that stream can still be sent as literals.
    pub(super) pending_sections: HashMap<u64, SectionReferences>,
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
            pending_sections: HashMap::new(),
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
            pending_sections: HashMap::new(),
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
        Ok(())
    }

    /// Peer Section Acknowledgement: raise KRC to at least `ric`.
    pub fn note_section_ack(&mut self, ric: u64) {
        if ric > self.known_received_count {
            self.known_received_count = ric.min(self.table.insert_count());
        }
    }

    pub fn outstanding_sections(&self) -> usize {
        self.pending_sections.len()
    }

    pub(super) fn may_track_section(&self, stream_id: u64) -> bool {
        self.outstanding_sections() < MAX_OUTSTANDING_SECTIONS
            && !self.pending_sections.contains_key(&stream_id)
    }

    pub(crate) fn apply_decoder_instruction(
        &mut self,
        instruction: DecoderInstruction,
    ) -> Result<(), QpackError> {
        match instruction {
            DecoderInstruction::InsertCountIncrement(delta) => self.note_peer_ici(delta)?,
            DecoderInstruction::SectionAcknowledgement(sid) => {
                let section = self
                    .pending_sections
                    .remove(&sid)
                    .ok_or(QpackError::Invalid)?;
                self.note_section_ack(section.ric);
            }
            DecoderInstruction::StreamCancellation(sid) => {
                self.pending_sections.remove(&sid);
            }
        }
        Ok(())
    }

    /// The table evicts oldest first. Retaining everything from the oldest
    /// outstanding reference also protects sections whose inserts are known
    /// to the peer but whose HEADERS have yet to be processed.
    fn eviction_floor(&self) -> u64 {
        self.pending_sections
            .values()
            .map(|section| section.first - 1)
            .fold(self.known_received_count, u64::min)
    }

    /// May one more section reference an insert the peer has not acknowledged?
    pub(super) fn may_block_another_stream(&self) -> bool {
        let blocking = self
            .pending_sections
            .values()
            .filter(|section| section.ric > self.known_received_count)
            .count();
        (blocking as u64) < self.peer_blocked_streams
    }

    /// Emit a Set Dynamic Table Capacity instruction and apply it locally.
    pub fn set_capacity_instruction(&mut self, capacity: usize) -> Result<Vec<u8>, QpackError> {
        self.table
            .set_capacity_with_ack_floor(capacity, Some(self.eviction_floor()))?;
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
            Some(self.eviction_floor()),
        )?;
        Ok(out)
    }

    /// Absolute insert index of a dynamic entry matching name+value, if any.
    pub fn find_absolute(&self, name: &str, value: &str) -> Option<u64> {
        let count = self.table.insert_count();
        for abs in self.table.oldest_absolute()?..=count {
            if let Some((n, v)) = self.table.get_absolute(abs)
                && n == name
                && v == value
            {
                return Some(abs);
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
    pub(super) fn encode_dynamic_indexed(
        &self,
        abs: u64,
        base: u64,
        out: &mut Vec<u8>,
    ) -> Option<()> {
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
