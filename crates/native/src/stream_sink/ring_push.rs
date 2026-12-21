//! Shared-memory ring buffer record framing, push, drop, and terminal commit.

use super::*;

/// The header fields a record carries besides its length.
#[derive(Clone, Copy)]
struct RecordFields {
    kind: RecordType,
    timestamp_ns: u64,
    stream_offset: u64,
    aux: u32,
}

impl RecordFields {
    const WRAP: Self = Self {
        kind: RecordType::Wrap,
        timestamp_ns: 0,
        stream_offset: 0,
        aux: 0,
    };
}

impl SinkRing {
    /// Ring-space cost of writing `rec_len` with the tail at `tail`,
    /// including the WRAP record or pad-to-end extension the position
    /// forces. Exact, not an upper bound: admission decisions use it.
    pub(super) fn cost_at(&self, tail: u32, rec_len: u32) -> u32 {
        let remainder = self.data_capacity - (tail & self.mask());
        if remainder >= rec_len + RECORD_HEADER_BYTES as u32 {
            rec_len
        } else if remainder >= rec_len {
            remainder
        } else {
            remainder + rec_len
        }
    }

    #[expect(
        unsafe_code,
        reason = "the record header is copied into validated shared memory in one documented block"
    )]
    fn write_header(&self, pos: u32, rec_len: u32, fields: RecordFields, payload_len: u32) {
        let RecordFields {
            kind,
            timestamp_ns,
            stream_offset,
            aux,
        } = fields;
        // Bytes 5..8 are reserved and stay zero.
        let mut header = [0u8; RECORD_HEADER_BYTES];
        header[0..4].copy_from_slice(&rec_len.to_le_bytes());
        header[4] = kind as u8;
        header[8..16].copy_from_slice(&timestamp_ns.to_le_bytes());
        header[16..24].copy_from_slice(&stream_offset.to_le_bytes());
        header[24..28].copy_from_slice(&payload_len.to_le_bytes());
        header[28..32].copy_from_slice(&aux.to_le_bytes());
        // SAFETY: pos + 32 <= data_capacity by the geometry invariant, which
        // holds because `tail` is private to the producer and only advances by
        // admitted costs.
        let p = unsafe { self.base.add(DATA_OFFSET + pos as usize) };
        // SAFETY: the 32 bytes at `p` are inside the data region as above, the
        // cursor pair keeps the consumer out of them, and `header` is a local.
        unsafe { std::ptr::copy_nonoverlapping(header.as_ptr(), p, RECORD_HEADER_BYTES) };
    }

    /// The stored record length at the current position. None requests a
    /// WRAP header followed by the unpadded record at position zero.
    pub(super) fn stored_length(remainder: u32, rec_len: u32) -> Option<u32> {
        if remainder >= rec_len + RECORD_HEADER_BYTES as u32 {
            Some(rec_len)
        } else if remainder >= rec_len {
            Some(remainder)
        } else {
            None
        }
    }

    /// Write one record at the tail, applying the WRAP / pad-to-end geometry
    /// rules, and publish TAIL. `cost` must be `cost_at(tail, rec_len)` and
    /// already admitted against the relevant budget.
    #[expect(
        unsafe_code,
        reason = "the payload is copied into validated shared memory in one documented block"
    )]
    fn commit(&mut self, rec_len: u32, cost: u32, fields: RecordFields, payload: &[u8]) {
        let tail = self.tail();
        let mut pos = tail & self.mask();
        let remainder = self.data_capacity - pos;
        let stored_len = if let Some(len) = Self::stored_length(remainder, rec_len) {
            len
        } else {
            self.write_header(pos, remainder, RecordFields::WRAP, 0);
            pos = 0;
            rec_len
        };
        self.write_header(pos, stored_len, fields, payload.len() as u32);
        if !payload.is_empty() {
            // SAFETY: header + payload fit below data_capacity by geometry.
            let dst = unsafe {
                self.base
                    .add(DATA_OFFSET + pos as usize + RECORD_HEADER_BYTES)
            };
            // SAFETY: `payload.len()` bytes from `dst` are inside the data
            // region as above, and a borrowed slice cannot overlap the ring.
            unsafe { std::ptr::copy_nonoverlapping(payload.as_ptr(), dst, payload.len()) };
        }
        self.tail = tail.wrapping_add(cost);
        let fill = self.fill();
        if fill > self.high_water {
            self.high_water = fill;
            self.config_u32(OFF_HIGH_WATER)
                .store(fill, Ordering::Relaxed);
        }
        self.config_u32(OFF_TAIL)
            .store(self.tail, Ordering::Release);
    }

    /// Push one data-class record (DATA or MESSAGE). Terminal types go
    /// through `push_terminal`, which is allowed to eat the reserve.
    pub fn push(
        &mut self,
        kind: RecordType,
        timestamp_ns: u64,
        stream_offset: u64,
        payload: &[u8],
    ) -> PushOutcome {
        debug_assert!(matches!(kind, RecordType::Data | RecordType::Message));
        let cap = max_payload_bytes(self.data_capacity);
        if payload.len() > cap {
            return PushOutcome::Oversized {
                len: payload.len(),
                cap,
            };
        }
        let rec_len = align8(RECORD_HEADER_BYTES + payload.len()) as u32;
        let usable = self.data_capacity - RESERVED_TAIL_BYTES;

        // A pending gap is disclosed before the record that follows it, so
        // the consumer sees the loss at the position it happened. Admission
        // is exact: gap cost at the current tail, record cost at the tail
        // the gap leaves behind.
        let tail = self.tail();
        let gap_cost = if self.pending_gap_records > 0 {
            self.cost_at(tail, RECORD_HEADER_BYTES as u32)
        } else {
            0
        };
        let record_cost = self.cost_at(tail.wrapping_add(gap_cost), rec_len);
        if self.fill() + gap_cost + record_cost > usable {
            return match self.mode {
                OverflowMode::Block => PushOutcome::WouldBlock,
                OverflowMode::DropNewest => {
                    self.note_drop(stream_offset);
                    self.config_u64(OFF_DROPPED_BYTES)
                        .fetch_add(payload.len() as u64, Ordering::Relaxed);
                    PushOutcome::Dropped
                }
            };
        }
        self.flush_pending_gap();
        let fields = RecordFields {
            kind,
            timestamp_ns,
            stream_offset,
            aux: 0,
        };
        self.commit(rec_len, record_cost, fields, payload);
        PushOutcome::Written
    }

    /// Commit the terminal record (EOF / ERROR / RESET). Draws on the
    /// 128-byte reserve, so it always fits; the state word makes it
    /// exactly-once. Returns false if a terminal was already committed.
    pub fn push_terminal(
        &mut self,
        kind: RecordType,
        timestamp_ns: u64,
        stream_offset: u64,
        payload: &[u8],
        aux: u32,
    ) -> bool {
        assert!(kind.is_terminal());
        assert!(payload.len() <= MAX_TERMINAL_PAYLOAD_BYTES);
        if self
            .config_u32(OFF_STATE)
            .compare_exchange(
                STATE_ACTIVE,
                STATE_TERMINAL_COMMITTED,
                Ordering::AcqRel,
                Ordering::Acquire,
            )
            .is_err()
        {
            return false;
        }
        let rec_len = align8(RECORD_HEADER_BYTES + payload.len()) as u32;
        // Disclose any still-pending gap first, but only when the terminal
        // still fits after it — the reserve guarantees the terminal, not the
        // gap. An undisclosed tail-end gap stays visible through the
        // droppedRecords/droppedBytes atomics.
        if self.pending_gap_records > 0 {
            let tail = self.tail();
            let gap_cost = self.cost_at(tail, RECORD_HEADER_BYTES as u32);
            let terminal_after = self.cost_at(tail.wrapping_add(gap_cost), rec_len);
            if self.fill() + gap_cost + terminal_after <= self.data_capacity {
                self.flush_pending_gap();
            }
        }
        let cost = self.cost_at(self.tail(), rec_len);
        // The reserve makes this unconditional: ordinary admission keeps
        // fill <= capacity - 128, and a terminal's worst-case cost (WRAP
        // <= 56 plus a 64-byte record, or an <= 88-byte pad-to-end) is 120.
        // The check reads only the private tail and `rec_len`: fill() reads
        // HEAD, which JavaScript can overwrite, so it must not decide a panic.
        debug_assert!(
            cost <= RESERVED_TAIL_BYTES,
            "terminal cost {cost} exceeds the {RESERVED_TAIL_BYTES} byte reserve"
        );
        let fields = RecordFields {
            kind,
            timestamp_ns,
            stream_offset,
            aux,
        };
        self.commit(rec_len, cost, fields, payload);
        true
    }

    fn note_drop(&mut self, stream_offset: u64) {
        if self.pending_gap_records == 0 {
            self.pending_gap_start_offset = stream_offset;
        }
        self.pending_gap_records += 1;
        self.config_u64(OFF_DROPPED_RECORDS)
            .fetch_add(1, Ordering::Relaxed);
    }

    fn flush_pending_gap(&mut self) {
        if self.pending_gap_records == 0 {
            return;
        }
        let count = u32::try_from(self.pending_gap_records).unwrap_or(u32::MAX);
        let cost = self.cost_at(self.tail(), RECORD_HEADER_BYTES as u32);
        let fields = RecordFields {
            kind: RecordType::DropGap,
            timestamp_ns: 0,
            stream_offset: self.pending_gap_start_offset,
            aux: count,
        };
        self.commit(RECORD_HEADER_BYTES as u32, cost, fields, &[]);
        self.pending_gap_records = 0;
    }
}
