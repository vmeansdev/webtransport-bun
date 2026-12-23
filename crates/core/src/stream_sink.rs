//! SAB ring core for the native stream sink (docs/RFC_STREAM_SINK.md §4).
//!
//! One producer (the native sink task; on wasm a TS `RingWriter` twin of this
//! code) writes length-prefixed records into a SharedArrayBuffer-backed byte
//! ring; one consumer (`SinkReader` in a worker) drains them with plain reads
//! ordered by an Acquire/Release cursor pair. This module is the layout
//! authority: every byte offset, flag, and record shape the TS side relies on
//! is defined and golden-pinned here.
//!
//! Concurrency contract: the producer owns TAIL and all record bytes ahead of
//! it, the consumer owns HEAD. The producer loads HEAD with Acquire before
//! reusing reclaimed bytes and publishes TAIL with Release after the record
//! bytes are written; the consumer mirrors that pair. Record payloads are
//! written non-atomically — the cursor pair orders them (RFC risk R2).
//!
//! Ring geometry invariant: a record header never straddles the region end,
//! and no record starts within 32 bytes of it. Enforced by two rules at write
//! time, given every `rec_len` is a multiple of 8:
//! - remainder in `[rec_len + 32, ..)`: write normally (next start keeps the
//!   invariant or lands exactly on the boundary);
//! - remainder in `[rec_len, rec_len + 32)`: extend the record to span the
//!   whole remainder ("pad-to-end") — the consumer trusts `payload_len`, so
//!   up to 31 bytes of tail padding are invisible to it;
//! - remainder below `rec_len`: emit a WRAP record spanning the remainder
//!   (>= 32 by the invariant) and continue at position zero.
//!
//! The pad-to-end arm is why the 128-byte terminal reserve suffices: the
//! worst terminal commit is WRAP (<= 56) + terminal (64) = 120 bytes. A pure
//! WRAP rule would allow WRAP (<= 88) + terminal = 152 and overrun it.

use once_cell::sync::Lazy;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};

pub const MAGIC: u32 = 0x5754_534B; // "WTSK"
pub const LAYOUT_VERSION: u32 = 1;
/// Data region start; the config/producer/consumer lines live below it.
pub const DATA_OFFSET: usize = 192;
pub const RECORD_HEADER_BYTES: usize = 32;
/// Capacity withheld from ordinary records so a terminal record (plus its
/// worst-case WRAP) can always commit on a "full" ring.
pub const RESERVED_TAIL_BYTES: u32 = 128;
/// Terminal payloads (error code strings) are capped so the reserve bound
/// holds: 32-byte header + 32-byte payload = one 64-byte record.
pub const MAX_TERMINAL_PAYLOAD_BYTES: usize = 32;
/// Structural bounds for the data region. Opening a sink imposes the
/// product minimum (64 KiB ring); the core only needs room for its own
/// geometry, which keeps unit tests on small rings honest.
pub const MIN_DATA_CAPACITY: u32 = 1024;
pub const MAX_DATA_CAPACITY: u32 = 1 << 30;

// Header word offsets (bytes). Config line is written once at init and
// read-only afterwards; producer and consumer lines sit on separate cache
// lines so the cursors never false-share.
const OFF_MAGIC: usize = 0;
const OFF_VERSION: usize = 4;
const OFF_CAPACITY: usize = 8;
const OFF_FLAGS: usize = 12;
const OFF_DATA_OFFSET: usize = 16;
const OFF_TAIL: usize = 64;
const OFF_STATE: usize = 68;
const OFF_DROPPED_RECORDS: usize = 72;
const OFF_DROPPED_BYTES: usize = 80;
const OFF_HIGH_WATER: usize = 88;
const OFF_HEAD: usize = 128;
const OFF_HEARTBEAT: usize = 132;

// Config `flags` bits (RFC §4).
pub const FLAG_FRAMING: u32 = 1 << 0;
pub const FLAG_DROP_NEWEST: u32 = 1 << 1;
pub const FLAG_CLOCK_WALL: u32 = 1 << 2;
pub const FLAG_PRODUCER_NOTIFIES: u32 = 1 << 3;

/// `sinkState` word values.
pub const STATE_ACTIVE: u32 = 0;
pub const STATE_TERMINAL_COMMITTED: u32 = 1;
pub const STATE_EXITED: u32 = 2;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum RecordType {
    Data = 1,
    Message = 2,
    Eof = 3,
    Error = 4,
    Reset = 5,
    Wrap = 6,
    DropGap = 7,
}

impl RecordType {
    fn from_wire(kind: u8) -> Option<Self> {
        Some(match kind {
            1 => Self::Data,
            2 => Self::Message,
            3 => Self::Eof,
            4 => Self::Error,
            5 => Self::Reset,
            6 => Self::Wrap,
            7 => Self::DropGap,
            _ => return None,
        })
    }

    pub fn is_terminal(self) -> bool {
        matches!(self, Self::Eof | Self::Error | Self::Reset)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OverflowMode {
    /// Ring full parks the producer (caller retries): lossless, QUIC flow
    /// control throttles the sender.
    Block,
    /// Ring full drops the record and counts it; a DROPGAP record discloses
    /// the gap to the consumer once space frees.
    DropNewest,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PushOutcome {
    Written,
    /// Block mode only: no room outside the terminal reserve. Nothing was
    /// written; the caller re-polls HEAD and retries.
    WouldBlock,
    /// Drop-newest mode only: the record was counted into the gap instead of
    /// written.
    Dropped,
    /// The payload is larger than any record this ring can hold. Nothing was
    /// written or counted; open-time caps keep the sink task from producing
    /// one, so reaching it is an internal fault.
    Oversized {
        len: usize,
        cap: usize,
    },
}

fn align8(len: usize) -> usize {
    (len + 7) & !7
}

/// Largest payload a ring of `data_capacity` accepts (RFC §4 sizing rule).
pub fn max_payload_bytes(data_capacity: u32) -> usize {
    (data_capacity as usize / 4) - RECORD_HEADER_BYTES
}

// ---------------------------------------------------------------------------
// Sink task
// ---------------------------------------------------------------------------

/// Process-wide bound on concurrently active sink tasks (RFC §6): a sink has
/// no channel or scratch buffer to bound, so this is a runaway-open backstop,
/// deliberately not the deferred-read semaphore — latency-critical
/// opens must never park behind bulk readers' permits. Fail-fast, no parking.
pub const SINK_TASK_LIMIT: usize = 1024;
pub static SINKS_ACTIVE: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
/// Cumulative drop-newest records lost across all sinks, for metricsSnapshot.
pub static SINK_DROPPED_RECORDS_TOTAL: AtomicU64 = AtomicU64::new(0);

/// Claim a sink slot; the returned guard releases it on drop (task exit or
/// failed open).
pub fn try_acquire_sink_slot() -> Option<SinkSlot> {
    let prior = SINKS_ACTIVE.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
    if prior >= SINK_TASK_LIMIT {
        SINKS_ACTIVE.fetch_sub(1, std::sync::atomic::Ordering::AcqRel);
        return None;
    }
    Some(SinkSlot(()))
}

pub struct SinkSlot(());

impl Drop for SinkSlot {
    fn drop(&mut self) {
        SINKS_ACTIVE.fetch_sub(1, std::sync::atomic::Ordering::AcqRel);
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SinkClock {
    /// CLOCK_MONOTONIC-style: nanoseconds since a process-wide anchor.
    /// NTP-immune; the open info carries the (monotonic, wall) anchor pair so
    /// consumers can map into wall time when they need to.
    Monotonic,
    /// CLOCK_REALTIME nanoseconds since the Unix epoch, for cross-host
    /// sender-stamp arithmetic.
    Wall,
}

static MONOTONIC_ANCHOR: Lazy<std::time::Instant> = Lazy::new(std::time::Instant::now);

pub fn clock_now_ns(clock: SinkClock) -> u64 {
    match clock {
        SinkClock::Monotonic => MONOTONIC_ANCHOR.elapsed().as_nanos() as u64,
        SinkClock::Wall => std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(0),
    }
}

/// Task-observable state mirror for `stats()`. The ring's in-band terminal
/// record is the ordering authority; this is the main thread's convenience.
pub const TASK_ACTIVE: u32 = 0;
pub const TASK_EOF: u32 = 1;
pub const TASK_ERROR: u32 = 2;
pub const TASK_RESET: u32 = 3;
pub const TASK_STALLED: u32 = 4;
pub const TASK_CLOSED: u32 = 5;

#[derive(Default)]
pub struct SinkCounters {
    pub bytes_in: AtomicU64,
    pub records: AtomicU64,
    pub pending_partial_bytes: AtomicU64,
    pub task_state: AtomicU32,
}

mod framing;
mod geometry;
mod options;
mod reader;
mod ring;
mod ring_push;
mod source;
mod task;

pub use framing::{Deframer, FrameFault, FramingConfig, ValidFraming};
pub use options::{ResolvedSinkOptions, SinkOpened, SinkOptions, SinkStats, resolve_sink_options};
pub use reader::{SinkReader, SinkRecord};
pub use ring::SinkRing;
pub use ring::ring_base;
pub use source::{SinkSource, SinkStop, SinkTaskConfig, SinkWireError};
pub use task::{SinkExitGuard, run_sink_task};

#[cfg(test)]
#[path = "stream_sink_tests.rs"]
mod tests;
