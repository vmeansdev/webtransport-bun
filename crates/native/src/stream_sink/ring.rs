//! Shared-memory ring buffer header, state inspection, and construction.

use super::*;

/// Producer half of the ring. Owned by exactly one task; `Send` but
/// deliberately not `Sync` (single-producer is a layout invariant, not a
/// convention). The consumer never sees this type — it works from the raw
/// buffer through the published layout.
pub struct SinkRing {
    pub(super) base: *mut u8,
    pub(super) data_capacity: u32,
    pub(super) mode: OverflowMode,
    /// Records dropped since the last DROPGAP commit (drop-newest mode).
    /// Byte counts live only in the `droppedBytes` atomic.
    pub(super) pending_gap_records: u64,
    /// Wire offset of the first byte the pending gap swallowed.
    pub(super) pending_gap_start_offset: u64,
    pub(super) high_water: u32,
}

// SAFETY: the producer task is the only party touching producer-owned state;
// all cross-thread words are atomics with explicit ordering.
unsafe impl Send for SinkRing {}

impl SinkRing {
    /// Decide whether the declared geometry is usable before touching the buffer.
    /// The caller still owns the allocation and lifetime checks required by init.
    pub(super) fn validate_layout(
        base: *mut u8,
        len: usize,
        data_capacity: u32,
    ) -> Result<(), String> {
        if base.is_null() || !(base as usize).is_multiple_of(8) {
            return Err("E_SINK_BAD_BUFFER: backing store is not 8-aligned".to_string());
        }
        if !data_capacity.is_power_of_two()
            || !(MIN_DATA_CAPACITY..=MAX_DATA_CAPACITY).contains(&data_capacity)
        {
            return Err(format!(
                "E_SINK_BAD_OPTIONS: data capacity {data_capacity} must be a power of two in [{MIN_DATA_CAPACITY}, {MAX_DATA_CAPACITY}]"
            ));
        }
        if len < DATA_OFFSET + data_capacity as usize {
            return Err(format!(
                "E_SINK_BAD_BUFFER: buffer holds {len} bytes, layout needs {}",
                DATA_OFFSET + data_capacity as usize
            ));
        }
        Ok(())
    }

    /// Validate a caller-supplied buffer and stamp the config line. `base`
    /// must be 8-aligned (SAB backing stores are) and `len` must cover the
    /// header lines plus a power-of-two data region within bounds.
    ///
    /// # Safety
    /// `base..base+len` must be valid for reads and writes for the lifetime
    /// of the returned ring and of every consumer attached to the same
    /// buffer, and no other producer may exist for it.
    pub unsafe fn init(
        base: *mut u8,
        len: usize,
        data_capacity: u32,
        flags: u32,
        mode: OverflowMode,
    ) -> Result<Self, String> {
        Self::validate_layout(base, len, data_capacity)?;
        std::ptr::write_bytes(base, 0, DATA_OFFSET);
        let ring = Self {
            base,
            data_capacity,
            mode,
            pending_gap_records: 0,
            pending_gap_start_offset: 0,
            high_water: 0,
        };
        ring.config_u32(OFF_MAGIC).store(MAGIC, Ordering::Relaxed);
        ring.config_u32(OFF_VERSION)
            .store(LAYOUT_VERSION, Ordering::Relaxed);
        ring.config_u32(OFF_CAPACITY)
            .store(data_capacity, Ordering::Relaxed);
        ring.config_u32(OFF_FLAGS).store(flags, Ordering::Relaxed);
        ring.config_u32(OFF_DATA_OFFSET)
            .store(DATA_OFFSET as u32, Ordering::Release);
        Ok(ring)
    }

    pub(super) fn config_u32(&self, offset: usize) -> &AtomicU32 {
        // SAFETY: init validated alignment and bounds; the offsets are
        // module constants inside the header lines.
        unsafe { &*(self.base.add(offset) as *const AtomicU32) }
    }

    pub(super) fn config_u64(&self, offset: usize) -> &AtomicU64 {
        unsafe { &*(self.base.add(offset) as *const AtomicU64) }
    }

    pub(super) fn mask(&self) -> u32 {
        self.data_capacity - 1
    }

    pub(super) fn tail(&self) -> u32 {
        // Sole producer: our own store is the only writer.
        self.config_u32(OFF_TAIL).load(Ordering::Relaxed)
    }

    pub(super) fn head(&self) -> u32 {
        // Pairs with the consumer's Release publish: the consumer is done
        // with everything below HEAD before we may overwrite it.
        self.config_u32(OFF_HEAD).load(Ordering::Acquire)
    }

    pub fn fill(&self) -> u32 {
        self.tail().wrapping_sub(self.head())
    }

    pub fn state(&self) -> u32 {
        self.config_u32(OFF_STATE).load(Ordering::Acquire)
    }

    pub fn set_exited(&self) {
        self.config_u32(OFF_STATE)
            .store(STATE_EXITED, Ordering::Release);
    }

    pub fn consumer_heartbeat(&self) -> u32 {
        self.config_u32(OFF_HEARTBEAT).load(Ordering::Acquire)
    }

    pub fn dropped_records(&self) -> u64 {
        self.config_u64(OFF_DROPPED_RECORDS).load(Ordering::Relaxed)
    }

    pub fn dropped_bytes(&self) -> u64 {
        self.config_u64(OFF_DROPPED_BYTES).load(Ordering::Relaxed)
    }

    pub fn high_water_bytes(&self) -> u32 {
        self.high_water
    }
}
