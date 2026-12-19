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
    /// The producer's cursor. Shared memory only carries a published copy:
    /// JavaScript can write that word, and a cursor read back from it could
    /// place a record outside the buffer.
    pub(super) tail: u32,
}

/// The pointer a ring writes through. Derived from the exclusive view, because
/// a pointer taken from a shared one must not be written through.
pub(crate) fn ring_base(view: &mut [u8]) -> *mut u8 {
    view.as_mut_ptr()
}

#[expect(
    unsafe_code,
    reason = "the ring owns a raw pointer into shared memory; Send is asserted by hand as documented"
)]
// SAFETY: the producer task is the only party touching producer-owned state;
// all cross-thread words are atomics with explicit ordering.
unsafe impl Send for SinkRing {}

impl SinkRing {
    /// Validate a caller-supplied buffer and stamp the config line. `base`
    /// must be 8-aligned (SAB backing stores are) and `len` must cover the
    /// header lines plus a power-of-two data region within bounds.
    ///
    /// # Safety
    /// `base..base+len` must be valid for reads and writes for the lifetime
    /// of the returned ring and of every consumer attached to the same
    /// buffer, and no other producer may exist for it.
    #[expect(
        unsafe_code,
        reason = "the caller vouches for the shared-memory span; init zeroes the header in one documented block"
    )]
    pub unsafe fn init(
        base: *mut u8,
        len: usize,
        data_capacity: u32,
        flags: u32,
        mode: OverflowMode,
    ) -> Result<Self, String> {
        Self::validate_layout(base.addr(), len, data_capacity)?;
        // SAFETY: `validate_layout` proved `len` covers the header lines, and
        // the caller promises `len` writable bytes with no other producer.
        unsafe { std::ptr::write_bytes(base, 0, DATA_OFFSET) };
        let ring = Self {
            base,
            data_capacity,
            mode,
            pending_gap_records: 0,
            pending_gap_start_offset: 0,
            high_water: 0,
            tail: 0,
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

    #[expect(
        unsafe_code,
        reason = "header words are atomics overlaid on validated shared memory"
    )]
    pub(super) fn config_u32(&self, offset: usize) -> &AtomicU32 {
        // SAFETY: init validated the bounds; the offsets are module constants
        // inside the header lines.
        let word = unsafe { self.base.add(offset) }.cast::<AtomicU32>();
        // SAFETY: in bounds as above, 4-aligned from the 8-aligned base, and
        // every access to the word goes through this atomic.
        unsafe { &*word }
    }

    #[expect(
        unsafe_code,
        reason = "header words are atomics overlaid on validated shared memory"
    )]
    pub(super) fn config_u64(&self, offset: usize) -> &AtomicU64 {
        // SAFETY: as for `config_u32`.
        let word = unsafe { self.base.add(offset) }.cast::<AtomicU64>();
        // SAFETY: as for `config_u32`; the 64-bit counters sit at multiples of
        // 8 from an 8-aligned base.
        unsafe { &*word }
    }

    pub(super) fn mask(&self) -> u32 {
        self.data_capacity - 1
    }

    pub(super) fn tail(&self) -> u32 {
        self.tail
    }

    /// Start both cursors at `start`, as if that many bytes had already passed.
    #[cfg(test)]
    pub(super) fn seed_cursors(&mut self, start: u32) {
        self.tail = start;
        self.config_u32(OFF_TAIL).store(start, Ordering::Relaxed);
        self.config_u32(OFF_HEAD).store(start, Ordering::Relaxed);
    }

    pub(super) fn head(&self) -> u32 {
        // Pairs with the consumer's Release publish: the consumer is done
        // with everything below HEAD before we may overwrite it.
        self.config_u32(OFF_HEAD).load(Ordering::Acquire)
    }

    /// Bytes the consumer has not released. HEAD is the consumer's word, so an
    /// impossible value reads as a full ring instead of overflowing admission.
    pub fn fill(&self) -> u32 {
        self.tail()
            .wrapping_sub(self.head())
            .min(self.data_capacity)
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
