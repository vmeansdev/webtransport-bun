//! Payload buffers whose native bytes are reported to the JavaScript GC.
//!
//! napi-rs converts its own `Buffer` with `napi_create_external_buffer` and
//! never calls `napi_adjust_external_memory` (its `Env::create_buffer_with_data`
//! does, and its docs say so). The engine therefore sees only the few-byte JS
//! wrapper and feels no pressure from the payload behind it. Under a datagram
//! flood the JS heap stays tiny, a full collection never runs, and the
//! unaccounted native bytes accumulate — measured at ~90MB/h on a 50
//! datagram/s soak, which is a slow OOM for any long-running server. Forcing
//! `Bun.gc(true)` on a timer reclaimed all of it, which is what proved the
//! bytes were collectable garbage the collector simply could not see.
//!
//! Accounting alone turned out not to be enough on Bun: its
//! `napi_adjust_external_memory` routes to JSC's *deprecated*
//! `deprecatedReportExtraMemory`, which records the bytes but never runs
//! `collectIfNecessaryOrDefer` — so the collector still never fires. What
//! does drive it is allocating the payload as a real `JSC::JSArrayBuffer`
//! (`napi_create_arraybuffer`), whose bytes go through the non-deprecated
//! `reportExtraMemoryAllocated`. `PayloadBuffer` therefore delivers small
//! payloads as Uint8Array-over-arraybuffer (the default), and keeps the
//! accounted external buffer for large ones where the copy would cost more
//! than the pressure is worth.

use std::ffi::c_void;
use std::mem::MaybeUninit;
use std::ptr;
use std::sync::OnceLock;

use napi::ValueType;
use napi::bindgen_prelude::{ToNapiValue, TypeName};
use napi::{Result, sys};

/// How ordinary (engine-owned) payloads reach JavaScript.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PayloadDeliveryMode {
    /// A `Uint8Array` over a true `napi_create_arraybuffer` allocation.
    ArrayBuffer,
    /// The escape hatch: `napi_create_buffer_copy`.
    BufferCopy,
}

impl PayloadDeliveryMode {
    /// The stable name the addon diagnostic reports to JavaScript.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ArrayBuffer => "arraybuffer",
            Self::BufferCopy => "buffer-copy",
        }
    }
}

/// The one resolved delivery mode for this process.
///
/// Small payloads default to a `Uint8Array` over a true
/// `napi_create_arraybuffer` allocation. In Bun, that constructs a real
/// `JSC::JSArrayBuffer`, whose creation reports its bytes through JSC's
/// non-deprecated `reportExtraMemoryAllocated` — the only accounting path
/// that also runs `collectIfNecessaryOrDefer`. Measured under a 1000
/// datagram/s load: full collections recur organically every ~15-20s and RSS
/// stays flat, where `napi_create_buffer_copy` delivery never triggered one
/// and grew ~100MB/h. `WEBTRANSPORT_PAYLOAD_DELIVERY=buffer-copy` is the
/// escape hatch back to the old path.
///
/// The environment is read exactly once. Both the conversion classifier and
/// the `nativePayloadDeliveryMode()` diagnostic read this same `OnceLock`, so
/// the reported mode is always the mode payloads actually took.
pub fn payload_delivery_mode() -> PayloadDeliveryMode {
    static MODE: OnceLock<PayloadDeliveryMode> = OnceLock::new();
    *MODE.get_or_init(
        || match std::env::var("WEBTRANSPORT_PAYLOAD_DELIVERY").as_deref() {
            Ok("buffer-copy") => PayloadDeliveryMode::BufferCopy,
            _ => PayloadDeliveryMode::ArrayBuffer,
        },
    )
}

/// Payloads at or below this size are copied into engine-owned memory instead
/// of being handed over as external buffers. Datagrams and stream chunks live
/// well under it, and the copy is what makes them collectable in practice.
/// Larger payloads keep the zero-copy path with external accounting, where the
/// copy would cost more than the pressure is worth.
pub const ENGINE_OWNED_MAX_BYTES: usize = 256 * 1024;

/// Which construction a payload of a given size takes. Pure: it decides, it
/// does not allocate, copy, or account.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PayloadDeliveryPlan {
    /// Zero-length payload — Rust's dangling pointer is unusable externally
    /// and an empty engine buffer needs no accounting.
    Empty,
    /// Engine-owned arraybuffer copy, the accounted-by-the-engine default.
    EngineOwnedArrayBuffer,
    /// Engine-owned `napi_create_buffer_copy`, the escape hatch.
    EngineOwnedBufferCopy,
    /// Handover of our own allocation, accounted explicitly by us.
    ExternalAccounted,
}

#[cfg(test)]
impl PayloadDeliveryPlan {
    /// Whether this plan makes an explicit `napi_adjust_external_memory`
    /// charge. Only the external handover does; every engine-owned path
    /// leaves accounting entirely to the engine. `to_napi_value` expresses the
    /// same rule structurally — the guard exists only in the external arm — so
    /// this is the assertion seam, not a second source of truth.
    pub(crate) fn charges_external_memory(self) -> bool {
        matches!(self, Self::ExternalAccounted)
    }
}

pub(crate) fn plan_delivery(len: usize, mode: PayloadDeliveryMode) -> PayloadDeliveryPlan {
    if len == 0 {
        return PayloadDeliveryPlan::Empty;
    }
    if len > ENGINE_OWNED_MAX_BYTES {
        return PayloadDeliveryPlan::ExternalAccounted;
    }
    match mode {
        PayloadDeliveryMode::ArrayBuffer => PayloadDeliveryPlan::EngineOwnedArrayBuffer,
        PayloadDeliveryMode::BufferCopy => PayloadDeliveryPlan::EngineOwnedBufferCopy,
    }
}

/// A payload handed to JavaScript as a `Uint8Array`, sized so the engine can
/// actually feel it: arraybuffer-backed copy for ordinary payloads, accounted
/// external `Buffer` for large ones.
///
/// `Shared` carries a refcounted transport buffer straight to the engine-owned
/// copy, so a retained datagram or stream chunk pays exactly one copy — the
/// arraybuffer one — instead of a dequeue copy first.
pub struct PayloadBuffer(PayloadSource);

pub(super) enum PayloadSource {
    Owned(Vec<u8>),
    Shared(bytes::Bytes),
}

impl From<Vec<u8>> for PayloadBuffer {
    fn from(bytes: Vec<u8>) -> Self {
        Self(PayloadSource::Owned(bytes))
    }
}

impl From<bytes::Bytes> for PayloadBuffer {
    fn from(bytes: bytes::Bytes) -> Self {
        Self(PayloadSource::Shared(bytes))
    }
}

impl AsRef<[u8]> for PayloadBuffer {
    fn as_ref(&self) -> &[u8] {
        match &self.0 {
            PayloadSource::Owned(v) => v,
            PayloadSource::Shared(b) => b,
        }
    }
}

impl PayloadBuffer {
    /// Take the bytes back for a payload that stays inside Rust (probe
    /// handlers echo without ever crossing into JS). Copies under `Shared`;
    /// in-Rust consumers should prefer `into_bytes`.
    pub fn into_vec(self) -> Vec<u8> {
        match self.0 {
            PayloadSource::Owned(v) => v,
            PayloadSource::Shared(b) => b.to_vec(),
        }
    }

    /// The bytes as a refcounted buffer, copy-free from either arm.
    pub fn into_bytes(self) -> bytes::Bytes {
        match self.0 {
            PayloadSource::Owned(v) => bytes::Bytes::from(v),
            PayloadSource::Shared(b) => b,
        }
    }
}

impl TypeName for PayloadBuffer {
    fn type_name() -> &'static str {
        // Small payloads arrive as plain Uint8Array views over an arraybuffer;
        // large ones as Buffer (a Uint8Array subclass). Declare the supertype.
        "Uint8Array"
    }

    fn value_type() -> ValueType {
        ValueType::Object
    }
}

/// Report `delta` bytes to the engine. Accounting is advisory: a failure must
/// not fail the payload delivery, but the +/- pair still has to balance, so
/// both directions ignore errors identically.
///
/// # Safety
/// `env` must be live and on its own JS thread.
#[expect(
    unsafe_code,
    reason = "napi_adjust_external_memory has no safe binding; one documented call"
)]
unsafe fn adjust_external_memory(env: sys::napi_env, delta: i64) {
    let mut adjusted = 0i64;
    // SAFETY: live `env` by contract; the out-pointer is local.
    let _ = unsafe { sys::napi_adjust_external_memory(env, delta, &mut adjusted) };
}

mod accounting;
mod napi_transfer;
#[cfg(test)]
use accounting::{ExternalAccountingGuard, ExternalMemoryAdjuster};
pub(crate) use accounting::{
    empty_payload_value, engine_owned_arraybuffer, engine_owned_buffer,
    external_payload_to_napi_value,
};

#[cfg(test)]
#[path = "payload_buffer_tests.rs"]
mod alloc_falsifier;
