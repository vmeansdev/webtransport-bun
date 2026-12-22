//! N-API StreamReadGroup handle and GroupBatch serialization.
#![expect(
    unsafe_code,
    reason = "ToNapiValue for GroupBatch builds the JS array through raw napi_sys calls; each block is one documented call"
)]

use super::*;
use crate::payload_buffer::{ChunksPayload, PayloadBuffer};
use crate::promise_napi::SpawnSettled;
use napi::bindgen_prelude::{Null, ToNapiValue, TypeName};
use napi::{Env, JsObject, Result};
use napi_derive::napi;
use std::future::Future;

/// The result of one `next()`: drained on the JS thread at resolution, so it
/// carries everything queued by then rather than what was queued at wake.
pub struct GroupBatch {
    shared: Arc<GroupShared>,
    max_entries: usize,
}

impl TypeName for GroupBatch {
    fn type_name() -> &'static str {
        "Array"
    }

    fn value_type() -> napi::ValueType {
        napi::ValueType::Object
    }
}

impl ToNapiValue for GroupBatch {
    /// A flat array `[key0, value0, key1, value1, ...]`: each value is the
    /// batch's `Uint8Array`, `null` for EOF, or the error code string — the
    /// same three shapes `readBatch` resolves with.
    ///
    /// Entries are taken off the queue **one at a time** and each payload is
    /// dropped — releasing its buffer and any receive reservation — as soon
    /// as its JavaScript copy exists, so at any moment at most one entry is
    /// held twice. The crossing also stops at `GROUP_CROSSING_MAX_BYTES`
    /// (`take_for_crossing`); what is left stays queued, under its
    /// reservations, for the next `next()`.
    unsafe fn to_napi_value(env: napi::sys::napi_env, val: Self) -> Result<napi::sys::napi_value> {
        if let Ok(mut queue) = val.shared.queue.lock() {
            queue.woken = false;
        }
        let mut array = std::ptr::null_mut();
        // SAFETY: napi calls this with a live `env` on the JS thread, inside a
        // handle scope that outlives every value made here.
        napi::check_status!(unsafe { napi::sys::napi_create_array(env, &mut array) })?;
        let mut taken = CrossingTally::default();
        while let Some(entry) =
            val.shared
                .take_for_crossing(&mut taken, val.max_entries, GROUP_CROSSING_MAX_BYTES)
        {
            // SAFETY: as above.
            let key = unsafe { u32::to_napi_value(env, entry.key)? };
            // Each arm consumes the payload: it is dropped (and its
            // reservation released) when the conversion returns.
            let value = match entry.payload {
                // SAFETY: as above.
                GroupPayload::Data(FeedChunk::Batch(batch)) => unsafe {
                    ChunksPayload::to_napi_value(env, batch.into())?
                },
                // SAFETY: as above.
                GroupPayload::Data(FeedChunk::Single(payload)) => unsafe {
                    PayloadBuffer::to_napi_value(env, payload.into())?
                },
                // SAFETY: as above.
                GroupPayload::End => unsafe { Null::to_napi_value(env, Null)? },
                // SAFETY: as above.
                GroupPayload::Error(code) => unsafe { String::to_napi_value(env, code)? },
            };
            let at = ((taken.entries - 1) * 2) as u32;
            // SAFETY: as above; `array` and `key` belong to this scope.
            napi::check_status!(unsafe { napi::sys::napi_set_element(env, array, at, key) })?;
            // SAFETY: as above; `array` and `value` belong to this scope.
            napi::check_status!(unsafe { napi::sys::napi_set_element(env, array, at + 1, value) })?;
        }
        Ok(array)
    }
}

/// What a `next()` promise rejects with when its task ends without settling it.
const NEXT_UNSETTLED: &str = "E_INTERNAL: read group next ended unsettled";

async fn next_batch(shared: Arc<GroupShared>, max_entries: usize) -> Option<GroupBatch> {
    loop {
        if shared.is_closed() {
            return None;
        }
        if shared.has_ready() {
            return Some(GroupBatch {
                shared,
                max_entries,
            });
        }
        shared.ready.notified().await;
    }
}

/// A process-level receive queue shared by many streams (see module docs).
#[napi]
pub struct StreamReadGroup {
    shared: Arc<GroupShared>,
    id: u32,
}

impl Default for StreamReadGroup {
    fn default() -> Self {
        Self::new()
    }
}

#[napi]
impl StreamReadGroup {
    #[napi(constructor)]
    pub fn new() -> Self {
        let shared = Arc::new(GroupShared::new());
        let id = NEXT_GROUP_ID.fetch_add(1, Ordering::Relaxed);
        if let Ok(mut groups) = GROUPS.lock() {
            groups.retain(|_, weak| weak.strong_count() > 0);
            groups.insert(id, Arc::downgrade(&shared));
        }
        Self { shared, id }
    }

    /// Create stream `key`'s credit (`credit` bytes, positive) before its
    /// handle's `feedReadGroup(id, key, ..)` is called. Throws if the key is
    /// still live; a prepared key that is cancelled before its feeder starts
    /// is forgotten, and that feeder then ends without reading.
    #[napi]
    pub fn prepare(&self, key: u32, credit: u32) -> Result<()> {
        self.shared
            .prepare(key, i64::from(credit))
            .map_err(napi::Error::from_reason)
    }

    /// Keys prepared or feeding (diagnostics and tests).
    #[napi(getter)]
    pub fn live_keys(&self) -> u32 {
        self.shared.live_keys() as u32
    }

    /// The id a handle's `feedReadGroup` names this group by.
    #[napi(getter)]
    pub fn id(&self) -> u32 {
        self.id
    }

    /// Resolve with up to `max_entries` queued entries once at least one is
    /// queued (or `wake` was called); null once the group is closed. Rejects
    /// only if its task ends without settling it. The wait owns the group's
    /// shared state, never the handle, and settles through promise_napi, so
    /// a worker torn down with a `next()` pending leaves both intact.
    #[napi(ts_return_type = "Promise<Array<number | Uint8Array | string | null> | null>")]
    pub fn next(&self, env: Env, max_entries: u32) -> Result<JsObject> {
        let batch = self.wait_next(max_entries);
        env.spawn_settled(NEXT_UNSETTLED, async move { Ok(batch.await) })
    }

    /// `next()`'s wait, owning the group's shared state.
    pub(crate) fn wait_next(
        &self,
        max_entries: u32,
    ) -> impl Future<Output = Option<GroupBatch>> + Send + use<> {
        next_batch(Arc::clone(&self.shared), max_entries as usize)
    }

    /// Return `bytes` of credit to stream `key`'s feeder. A key with no live
    /// feeder is ignored: the stream already ended.
    #[napi]
    pub fn grant(&self, key: u32, bytes: u32) {
        if let Some(credit) = self.shared.credit(key) {
            credit
                .available
                .fetch_add(i64::from(bytes), Ordering::AcqRel);
            credit.notify.notify_one();
        }
    }

    /// Stop stream `key`'s feeder at its next credit check. Entries the key
    /// already queued are purged now, and whatever a read still in flight
    /// returns (the owner's stop/reset/dispose usually aborts it) is dropped
    /// natively rather than queued — in both cases releasing the payload and
    /// any reservation it holds, so a cancelled key never leaves anything in
    /// the queue (`GroupShared::cancel`, `push_fed`).
    /// A prepared key whose feeder has not started is forgotten, and that
    /// feeder ends before it reads. A key that is no longer live is ignored:
    /// nothing is remembered, so no cancel is ever lost or left behind.
    #[napi]
    pub fn cancel(&self, key: u32) {
        self.shared.cancel(key);
    }

    /// Every data entry the feeders produced since the group was made
    /// (monotonic; compared with `batchedEntries` on the same side).
    #[napi(getter)]
    pub fn data_entries(&self) -> f64 {
        self.shared.data_entries.load(Ordering::Relaxed) as f64
    }

    /// Resolve the pending `next` even if nothing is queued.
    #[napi]
    pub fn wake(&self) {
        if let Ok(mut queue) = self.shared.queue.lock() {
            queue.woken = true;
        }
        self.shared.ready.notify_one();
    }

    /// Close the group: `next` resolves null, feeders stop at their next
    /// credit check, and queued entries are dropped.
    #[napi]
    pub fn close(&self) {
        self.shared.close();
    }

    /// Data entries produced by the batched read since the group was made
    /// (monotonic; the JS instrument windows it by subtraction).
    #[napi(getter)]
    pub fn batched_entries(&self) -> f64 {
        self.shared.batched_entries.load(Ordering::Relaxed) as f64
    }

    /// Payload bytes queued and not yet drained (diagnostics and tests).
    #[napi(getter)]
    pub fn queued_bytes(&self) -> f64 {
        self.shared.queued_bytes() as f64
    }

    /// Entries queued and not yet drained (diagnostics and tests).
    #[napi(getter)]
    pub fn queued(&self) -> u32 {
        self.shared
            .queue
            .lock()
            .map(|q| q.len() as u32)
            .unwrap_or(0)
    }
}
