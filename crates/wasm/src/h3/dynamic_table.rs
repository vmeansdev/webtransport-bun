//! QPACK dynamic table and decoder state.

use super::*;

#[derive(Debug, Clone)]
pub(super) struct DynEntry {
    pub(super) name: String,
    pub(super) value: String,
}

/// Bounded QPACK dynamic table (RFC 9204 §3.2).
#[derive(Debug, Clone)]
pub struct DynamicTable {
    /// Oldest at front, newest at back.
    pub(super) entries: VecDeque<DynEntry>,
    /// Current capacity (bytes); starts at 0 until Set Capacity.
    pub(super) capacity: usize,
    /// SETTINGS / local hard cap.
    pub(super) max_capacity: usize,
    /// Sum of entry sizes currently in the table.
    pub(super) size: usize,
    /// Total inserts ever (absolute index of newest entry when non-empty).
    pub(super) insert_count: u64,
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

    pub(super) fn entry_size(name: &str, value: &str) -> usize {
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

    pub(super) fn evict_to_fit(
        &mut self,
        additional: usize,
        ack_floor: Option<u64>,
    ) -> Result<(), QpackError> {
        while !self.entries.is_empty() && self.size.saturating_add(additional) > self.capacity {
            if let (Some(oldest), Some(floor)) = (self.oldest_absolute(), ack_floor) {
                if oldest > floor {
                    return Err(QpackError::Invalid);
                }
            }
            if let Some(e) = self.entries.pop_front() {
                self.size = self
                    .size
                    .saturating_sub(Self::entry_size(&e.name, &e.value));
            }
        }
        if self.size.saturating_add(additional) > self.capacity {
            return Err(QpackError::Invalid);
        }
        Ok(())
    }

    pub(super) fn oldest_absolute(&self) -> Option<u64> {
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
    pub(super) table: DynamicTable,
    pub(super) max_blocked_streams: u64,
    /// Inserts we have acknowledged to the peer via decoder-stream ICI.
    pub(super) known_received_count: u64,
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
