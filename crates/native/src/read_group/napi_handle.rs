//! N-API StreamReadGroup handle and GroupBatch serialization.
#![expect(
    unsafe_code,
    reason = "ToNapiValue for GroupBatch builds the JS array through raw napi_sys calls; each block is one documented call"
)]

use super::*;
use crate::error::WtError;
use crate::napi_error::{Failure, throw};
use crate::payload_buffer::{ChunksPayload, PayloadBuffer};
use crate::promise_napi::SpawnSettled;
use napi::bindgen_prelude::{Null, ToNapiValue, TypeName};
use napi::{Env, JsObject, Result};
use napi_derive::napi;

/// The result of one `next()`: drained on the JS thread at resolution, so it
/// carries everything queued by then rather than what was queued at wake.
pub struct GroupBatch(ReadyBatch);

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
    /// batch's `Uint8Array`, `null` for EOF, or the failure as an `Error` — the
    /// same three shapes `readBatch` resolves with.
    ///
    /// Entries are taken off the queue **one at a time** and each payload is
    /// dropped — releasing its buffer and any receive reservation — as soon
    /// as its JavaScript copy exists (see `TakenEntries`).
    unsafe fn to_napi_value(env: napi::sys::napi_env, val: Self) -> Result<napi::sys::napi_value> {
        let mut array = std::ptr::null_mut();
        // SAFETY: napi calls this with a live `env` on the JS thread, inside a
        // handle scope that outlives every value made here.
        napi::check_status!(unsafe { napi::sys::napi_create_array(env, &mut array) })?;
        for (index, entry) in val.0.into_iter().enumerate() {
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
                GroupPayload::Error(error) => unsafe {
                    Failure::to_napi_value(env, Failure(error))?
                },
            };
            let at = (index * 2) as u32;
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

/// A process-level receive queue shared by many streams (see module docs).
#[napi]
pub struct StreamReadGroup {
    group: ReadGroup,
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
        Self {
            group: ReadGroup::new(),
        }
    }

    /// Create stream `key`'s credit (`credit` bytes, positive) before its
    /// handle's `feedReadGroup(id, key, ..)` is called. Throws if the key is
    /// still live; a prepared key that is cancelled before its feeder starts
    /// is forgotten, and that feeder then ends without reading.
    #[napi]
    pub fn prepare(&self, env: Env, key: u32, credit: u32) -> Result<()> {
        self.group
            .prepare(key, credit)
            .map_err(|refusal| throw(env, WtError::exact(refusal)))
    }

    /// Keys prepared or feeding (diagnostics and tests).
    #[napi(getter)]
    pub fn live_keys(&self) -> u32 {
        self.group.live_keys() as u32
    }

    /// The id a handle's `feedReadGroup` names this group by.
    #[napi(getter)]
    pub fn id(&self) -> u32 {
        self.group.id()
    }

    /// Resolve with up to `max_entries` queued entries once at least one is
    /// queued (or `wake` was called); null once the group is closed. Rejects
    /// only if its task ends without settling it. The wait owns the group's
    /// shared state, never the handle, and settles through promise_napi, so
    /// a worker torn down with a `next()` pending leaves both intact.
    #[napi(ts_return_type = "Promise<Array<number | Uint8Array | Error | null> | null>")]
    pub fn next(&self, env: Env, max_entries: u32) -> Result<JsObject> {
        let batch = self.group.wait_next(max_entries as usize);
        env.spawn_settled(
            NEXT_UNSETTLED,
            async move { Ok(batch.await.map(GroupBatch)) },
        )
    }

    /// Return `bytes` of credit to stream `key`'s feeder. A key with no live
    /// feeder is ignored: the stream already ended.
    #[napi]
    pub fn grant(&self, key: u32, bytes: u32) {
        self.group.grant(key, bytes);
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
        self.group.cancel(key);
    }

    /// Every data entry the feeders produced since the group was made
    /// (monotonic; compared with `batchedEntries` on the same side).
    #[napi(getter)]
    pub fn data_entries(&self) -> f64 {
        self.group.data_entries() as f64
    }

    /// Resolve the pending `next` even if nothing is queued.
    #[napi]
    pub fn wake(&self) {
        self.group.wake();
    }

    /// Close the group: `next` resolves null, feeders stop at their next
    /// credit check, and queued entries are dropped.
    #[napi]
    pub fn close(&self) {
        self.group.close();
    }

    /// Data entries produced by the batched read since the group was made
    /// (monotonic; the JS instrument windows it by subtraction).
    #[napi(getter)]
    pub fn batched_entries(&self) -> f64 {
        self.group.batched_entries() as f64
    }

    /// Payload bytes queued and not yet drained (diagnostics and tests).
    #[napi(getter)]
    pub fn queued_bytes(&self) -> f64 {
        self.group.queued_bytes() as f64
    }

    /// Entries queued and not yet drained (diagnostics and tests).
    #[napi(getter)]
    pub fn queued(&self) -> u32 {
        self.group.queued() as u32
    }
}
