//! Budget-tracked StreamChunk and zero-copy CoalescedChunks N-API delivery.

use super::*;
use napi::Result;
use std::sync::Arc;

pub struct StreamChunk {
    data: StreamData,
    budget: Option<StreamBudget>,
    reserved: u64,
}

pub(super) enum StreamData {
    Owned(Vec<u8>),
    Shared(bytes::Bytes),
}

impl StreamChunk {
    pub fn new(data: Vec<u8>, budget: Option<StreamBudget>, reserved: u64) -> Self {
        Self {
            data: StreamData::Owned(data),
            budget,
            reserved,
        }
    }

    /// A chunk over the transport's refcounted buffer. Only the synchronous
    /// deferred-read path uses this: the chunk is taken immediately, so the
    /// parent recv buffer is never pinned in a queue.
    pub fn new_shared(data: bytes::Bytes, budget: Option<StreamBudget>, reserved: u64) -> Self {
        Self {
            data: StreamData::Shared(data),
            budget,
            reserved,
        }
    }

    /// Move the payload out. The reservation is still released when the chunk is
    /// dropped at the end of the caller's scope.
    pub fn take(mut self) -> Vec<u8> {
        match std::mem::replace(&mut self.data, StreamData::Owned(Vec::new())) {
            StreamData::Owned(v) => v,
            StreamData::Shared(b) => b.to_vec(),
        }
    }

    /// Move the payload out refcounted, copy-free from either arm.
    pub fn take_bytes(mut self) -> bytes::Bytes {
        match std::mem::replace(&mut self.data, StreamData::Owned(Vec::new())) {
            StreamData::Owned(v) => bytes::Bytes::from(v),
            StreamData::Shared(b) => b,
        }
    }

    /// Borrow the payload while keeping the reservation held (write bridge: the
    /// budget stays reserved until the write completes and the chunk drops).
    pub fn as_bytes(&self) -> &[u8] {
        match &self.data {
            StreamData::Owned(v) => v,
            StreamData::Shared(b) => b,
        }
    }
}

impl Drop for StreamChunk {
    fn drop(&mut self) {
        if self.reserved > 0 {
            if let Some(ref b) = self.budget {
                b.release(self.reserved);
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Receive-side chunk batching
// ---------------------------------------------------------------------------

/// Upper bound on one batched crossing, whatever the caller asks for. Beyond
/// this a larger budget buys nothing — the engine allocation per crossing grows
/// with it — and one stream could pin an arbitrarily large payload.
pub(crate) const STREAM_BATCH_MAX_BYTES: usize = 1024 * 1024;

/// The byte budget for one batched crossing, reconciled against the per-stream
/// receive window.
///
/// `max_stream` is `maxQueuedBytesPerStream`, the same limit `transport_memory`
/// derives `stream_receive_window` from, so a budget above it can never be
/// filled and only inflates the JS-side allocation. The floor is one byte, not
/// zero: a batch that cannot fit anything would park forever on its first chunk
/// (the datagram park-forever class, 5ad0245).
pub(super) fn resolve_batch_budget(requested: u32, budget: Option<&StreamBudget>) -> usize {
    let window = budget
        .map(|b| usize::try_from(b.max_stream).unwrap_or(usize::MAX))
        .unwrap_or(STREAM_BATCH_MAX_BYTES);
    let cap = STREAM_BATCH_MAX_BYTES.min(window).max(1);
    (requested as usize).clamp(1, cap)
}

/// Poll a future exactly once, taking its output only if it is already ready.
///
/// This is the "take only what is already there" primitive for the deferred
/// direct path, which has no queue of its own to `try_recv` from. Quinn
/// documents `read_chunk` as cancel-safe, so a `Pending` poll consumes nothing
/// and dropping the future loses no data. The noop waker it registers replaces
/// quinn's blocked-reader entry for this stream, which is harmless: we hold the
/// stream exclusively, and the next read registers a real waker before parking,
/// re-reading the assembler from scratch.
pub(super) fn poll_once<F: std::future::Future>(fut: F) -> Option<F::Output> {
    let mut fut = std::pin::pin!(fut);
    let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
    match fut.as_mut().poll(&mut cx) {
        std::task::Poll::Ready(value) => Some(value),
        std::task::Poll::Pending => None,
    }
}

/// One receive-side crossing's worth of stream data, delivered to JavaScript as
/// a single `Uint8Array`.
///
/// The chunks stay alive until `to_napi_value` has copied them into the engine's
/// allocation, so every three-tier byte reservation behind them is released on
/// JS consumption and never at coalesce time. The copy into that allocation is
/// the only copy the bytes pay, which is what keeps coalescing compatible with
/// the refcounted-payload flow.
pub struct CoalescedChunks {
    chunks: Vec<StreamChunk>,
    pub(super) len: usize,
}

impl CoalescedChunks {
    /// Total payload bytes across the chunks.
    pub(crate) fn len(&self) -> usize {
        self.len
    }

    #[cfg(test)]
    pub(crate) fn for_tests(bytes: Vec<u8>) -> Self {
        Self::new(vec![StreamChunk::new(bytes, None, 0)])
    }

    #[cfg(test)]
    pub(crate) fn from_chunks_for_tests(chunks: Vec<StreamChunk>) -> Self {
        Self::new(chunks)
    }

    pub(super) fn new(chunks: Vec<StreamChunk>) -> Self {
        let len = chunks.iter().map(|chunk| chunk.as_bytes().len()).sum();
        Self { chunks, len }
    }

    pub(super) fn copy_to(&self, dst: &mut [u8]) {
        let mut at = 0;
        for chunk in &self.chunks {
            let bytes = chunk.as_bytes();
            dst[at..at + bytes.len()].copy_from_slice(bytes);
            at += bytes.len();
        }
    }

    /// The bytes as one owned allocation, for the external-handover arm. Taken
    /// by reference so the chunks — and their reservations — outlive the
    /// handover itself.
    pub(super) fn to_contiguous(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(self.len);
        for chunk in &self.chunks {
            out.extend_from_slice(chunk.as_bytes());
        }
        out
    }
}

impl napi::bindgen_prelude::TypeName for CoalescedChunks {
    fn type_name() -> &'static str {
        "Uint8Array"
    }

    fn value_type() -> napi::ValueType {
        napi::ValueType::Object
    }
}

impl napi::bindgen_prelude::ToNapiValue for CoalescedChunks {
    unsafe fn to_napi_value(env: napi::sys::napi_env, val: Self) -> Result<napi::sys::napi_value> {
        use crate::payload_buffer::{
            empty_payload_value, engine_owned_arraybuffer, engine_owned_buffer,
            external_payload_to_napi_value, payload_delivery_mode, plan_delivery,
            PayloadDeliveryPlan,
        };
        let len = val.len;
        match plan_delivery(len, payload_delivery_mode()) {
            PayloadDeliveryPlan::Empty => unsafe { empty_payload_value(env) },
            PayloadDeliveryPlan::EngineOwnedArrayBuffer => unsafe {
                engine_owned_arraybuffer(env, len, |dst| val.copy_to(dst))
            },
            PayloadDeliveryPlan::EngineOwnedBufferCopy => unsafe {
                engine_owned_buffer(env, len, |dst| val.copy_to(dst))
            },
            PayloadDeliveryPlan::ExternalAccounted => unsafe {
                external_payload_to_napi_value(env, val.to_contiguous(), len)
            },
        }
    }
}
