//! Cross-stream batched receive delivery: one N-API crossing hands JavaScript
//! the queued chunks of many streams.
//!
//! G11's arm-T diagnosis (D35) located the app path's cost in the crossings,
//! not in per-chunk latency: at 100 streams × 3 Mbps the JS reader made ~26 k
//! crossings a second of ~1.4 KB each, every one a separate promise
//! resolution on the JS thread. `readBatch` cannot help there — each stream
//! only ever has one frame queued when its read parks. The native frame sink
//! (`frame_sink.rs`) showed that a drain across streams removes the cost, but
//! it moved the deframe and the stamp into native code and polled its ring on
//! an idle timer, which inflated the app-level p99 by the timer period.
//!
//! A **read group** keeps everything the product read path does and changes
//! only how bytes reach the JS thread:
//!
//!  * each stream runs a *feeder* (`feedReadGroup` on its handle) that loops
//!    the handle's own `read_batch_inner` — the same bridge, budgets, and
//!    terminal semantics `readBatch` crosses into — and pushes each batch,
//!    EOF, or error code into the group's queue;
//!  * the group's `next()` is woken by a [`Notify`] the first push signals —
//!    no idle timer — and its result is **drained on the JS thread** when the
//!    promise resolves, so every entry queued while the event loop was busy
//!    rides the same crossing;
//!  * JavaScript demultiplexes the entries into each stream's web readable,
//!    and the delivery stamp is taken there, as it always was.
//!
//! **Backpressure is demand.** A feeder reads only while its byte credit is
//! positive and each read spends its length. JavaScript grants credit for a
//! read the stream's consumer is waiting on (one byte of credit per
//! outstanding pull, `grant`) and for one more after each chunk a waiting
//! read took (Bun pulls a byte stream once for several waiting reads), so a
//! feeder makes exactly the reads the direct readable makes: at most one
//! chunk ahead of the consumer. That chunk keeps its reservation in the
//! handle's `ReadHold` while it waits in the readable's queue, so the receive
//! budgets (`maxQueuedBytesGlobal` / `PerSession` / `PerStream`) stay
//! authoritative — everything else a stalled consumer has not asked for stays
//! in the transport under QUIC flow control and the native reservations,
//! exactly as with a parked `read`. What the group saves is unchanged: every
//! stream whose read completed while the event loop was busy crosses in one
//! `next()` resolution.
//!
//! **Lifecycle.** JavaScript `prepare`s a key synchronously before it calls
//! `feedReadGroup`, so a key's native state exists from the moment JavaScript
//! could cancel it: a cancel either finds the key (prepared or feeding) or
//! the key's feeder already ended, and nothing has to be remembered for a
//! feeder that has not registered yet.
//!
//! On by default in the JS layer (`WEBTRANSPORT_STREAM_READ_GROUP=0` turns
//! it off); the group is created lazily on the first accepted stream, and
//! nothing creates one when the knob is off.

use napi::bindgen_prelude::{Null, ToNapiValue, TypeName};
use napi::Result;
use napi_derive::napi;
use once_cell::sync::Lazy;
use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Weak};
use tokio::sync::Notify;

use crate::client_stream::CoalescedChunks;
use crate::payload_buffer::PayloadBuffer;

/// One feeder read's bytes, in the shape the handle's own read produced:
/// `readBatch`'s coalesced chunks when the batch knob is on, `read`'s single
/// payload when it is off — so a group-fed stream crosses exactly the chunks
/// its direct readable would have, only many streams at a time.
pub(crate) enum FeedChunk {
    Batch(CoalescedChunks),
    Single(PayloadBuffer),
}

impl FeedChunk {
    fn len(&self) -> usize {
        match self {
            FeedChunk::Batch(batch) => batch.len(),
            FeedChunk::Single(payload) => payload.as_ref().len(),
        }
    }
}

/// What one queued entry carries.
pub(crate) enum GroupPayload {
    Data(FeedChunk),
    End,
    Error(String),
}

struct GroupEntry {
    key: u32,
    payload: GroupPayload,
}

/// One stream's credit: bytes its feeder may still read before JavaScript
/// grants more. Signed because a read overshoots the remainder by up to one
/// chunk (one byte of credit admits one read).
pub(crate) struct Credit {
    available: AtomicI64,
    cancelled: AtomicBool,
    /// Set when the key's feeder claims the prepared credit.
    claimed: AtomicBool,
    notify: Notify,
}

impl Credit {
    fn new(initial: i64) -> Self {
        Self {
            available: AtomicI64::new(initial),
            cancelled: AtomicBool::new(false),
            claimed: AtomicBool::new(false),
            notify: Notify::new(),
        }
    }
}

#[derive(Default)]
struct GroupQueue {
    entries: VecDeque<GroupEntry>,
    /// Set by `wake`: the pending `next` resolves even with nothing queued,
    /// so the JS pump can observe that it has no streams left and stop.
    woken: bool,
}

/// Prepared and feeding keys' credits: exactly the keys JavaScript may still
/// cancel, so the map is bounded by live streams and nothing else.
#[derive(Default)]
struct Credits {
    live: HashMap<u32, Arc<Credit>>,
}

/// What a feeder's claim of its prepared key found.
enum Registration {
    Fed(Arc<Credit>),
    /// The key is already being fed.
    Duplicate,
    /// The key is not prepared: it was cancelled before the feeder started
    /// (cancel removes an unclaimed key), or never prepared.
    NotPrepared,
}

pub(crate) struct GroupShared {
    queue: Mutex<GroupQueue>,
    ready: Notify,
    closed: AtomicBool,
    credits: Mutex<Credits>,
    /// Data entries a feeder produced with `read_batch_inner` (the batch knob
    /// on) — measured here, where the read happened, so the harness's knob
    /// provenance check grades what ran rather than what was configured.
    batched_entries: AtomicU64,
    /// Every data entry a feeder produced, counted beside `batched_entries`
    /// so the two are compared on one side in one window.
    data_entries: AtomicU64,
}

mod napi_handle;
mod shared;

pub use napi_handle::{GroupBatch, StreamReadGroup};
pub(crate) use shared::{lookup_group, run_feeder, CrossingTally, GROUP_CROSSING_MAX_BYTES};
use shared::{GROUPS, NEXT_GROUP_ID};

#[cfg(test)]
#[path = "read_group_tests.rs"]
mod tests;
