//! Native read-sink active handle, SAB reference counter, and open context.

use super::*;
use crate::read_ownership::ReadOwnership;
use crate::stream_sink::{SinkCounters, SinkStop};
use napi::{Env, JsTypedArray, Result};
use napi_derive::napi;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

pub(crate) struct ActiveSink {
    pub(super) stop: Arc<SinkStop>,
    pub(super) exited: Arc<SinkStop>,
    pub(super) counters: Arc<SinkCounters>,
    pub(super) buffer_ref: SinkBufferRef,
}

/// The sink's SharedArrayBuffer pin, shared between the handle (the
/// `sinkReleaseBuffer` fast path) and the task's exit callback. Whichever
/// takes the `Option` first unrefs it; the other finds it empty.
pub(super) type SinkBufferRef = Arc<Mutex<Option<CountedRef>>>;

/// Strong N-API references to sink buffers that have not been unref'd yet.
/// `napi::Ref` does not unref on drop, so this is the only witness that every
/// reference taken at open is eventually given back.
pub(super) static SINK_BUFFER_REFS_LIVE: AtomicUsize = AtomicUsize::new(0);

/// Live sink-buffer references in this process. Unconditionally compiled like
/// the other `*_for_tests` / snapshot seams in this crate, since the TS suites
/// load the release build; the cost is one atomic.
#[napi]
pub fn sink_buffer_refs_live_for_tests() -> u32 {
    SINK_BUFFER_REFS_LIVE.load(Ordering::Acquire) as u32
}

pub(super) struct CountedRef(napi::Ref<()>);

impl CountedRef {
    pub(super) fn new(env: Env, sab: &JsTypedArray) -> Result<Self> {
        let inner = env.create_reference(sab)?;
        SINK_BUFFER_REFS_LIVE.fetch_add(1, Ordering::AcqRel);
        Ok(Self(inner))
    }

    pub(super) fn release(mut self, env: Env) {
        let _ = self.0.unref(env);
        SINK_BUFFER_REFS_LIVE.fetch_sub(1, Ordering::AcqRel);
    }
}

/// Take the pin out of `slot` and unref it. Idempotent; JS thread only.
pub(super) fn release_sink_buffer_ref(env: Env, slot: &Mutex<Option<CountedRef>>) {
    let taken = match slot.lock() {
        Ok(mut guard) => guard.take(),
        Err(poisoned) => poisoned.into_inner().take(),
    };
    if let Some(buffer_ref) = taken {
        buffer_ref.release(env);
    }
}

/// The pieces of a receive handle a sink open needs; both handle shapes
/// carry them, so the open path is written once (DirectReadCtx precedent).
pub(super) struct SinkOpenCtx<'a> {
    pub(super) ownership: &'a ReadOwnership,
    pub(super) deferred_recv: &'a Mutex<Option<(wtransport::RecvStream, StreamGuard)>>,
    pub(super) deferred_terminal: &'a TerminalLatch,
    pub(super) direct_bytes_consumed: &'a AtomicU64,
    pub(super) sink: &'a Mutex<Option<Arc<ActiveSink>>>,
    pub(super) runtime: BridgeRuntime,
}

pub(super) fn sink_of(slot: &Mutex<Option<Arc<ActiveSink>>>) -> Option<Arc<ActiveSink>> {
    slot.lock().ok().and_then(|guard| guard.clone())
}

pub(super) fn fire_sink_stop(slot: &Mutex<Option<Arc<ActiveSink>>>) {
    if let Some(sink) = sink_of(slot) {
        sink.stop.fire();
    }
}

/// N-API reports a SharedArrayBuffer as not an ArrayBuffer (V8 and
/// JavaScriptCore alike), so `true` means the view's buffer can be detached.
#[expect(
    unsafe_code,
    reason = "napi-rs has no safe ArrayBuffer kind query; one napi_is_arraybuffer call on this scope's handles"
)]
pub(super) fn is_detachable(env: Env, buffer: &napi::JsArrayBuffer) -> Result<bool> {
    use napi::NapiRaw;
    // SAFETY: the handle is live for this call's scope on the JS thread.
    let value = unsafe { buffer.raw() };
    let mut detachable = false;
    // SAFETY: `env` and `value` belong to the same live call scope.
    napi::check_status!(unsafe {
        napi::sys::napi_is_arraybuffer(env.raw(), value, &mut detachable)
    })?;
    Ok(detachable)
}
