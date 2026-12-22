//! Lending a JavaScript SharedArrayBuffer to a stream's native read sink.

mod options;
mod pin;
mod teardown;

pub(super) use options::{NativeStreamSinkOptions, StreamSinkOpenInfo, StreamSinkStatsSnapshot};
pub use pin::sink_buffer_refs_live_for_tests;

use super::sink_open::{Producer, SinkLease};
use crate::stream_sink::{ResolvedSinkOptions, SinkOpened, SinkRing, ring_base};
use napi::bindgen_prelude::Either;
use napi::{Env, JsTypedArray, TypedArrayType};
use pin::{CountedRef, SinkBufferRef, is_detachable, release_sink_buffer_ref};
use std::sync::{Arc, OnceLock};

/// One handle's pin: set by the open that succeeds, of which there is one.
#[derive(Default)]
pub(super) struct SinkPin(OnceLock<SinkBufferRef>);

impl SinkPin {
    /// Run `open` with the lease over `sab`, and keep the pin if it succeeds.
    pub(super) fn open(
        &self,
        env: Env,
        sab: JsTypedArray,
        open: impl FnOnce(Lender) -> Result<SinkOpened, String>,
    ) -> Either<StreamSinkOpenInfo, String> {
        let pin = SinkBufferRef::default();
        let lender = Lender {
            env,
            sab,
            pin: Arc::clone(&pin),
        };
        match open(lender) {
            Ok(opened) => {
                let _ = self.0.set(pin);
                Either::A(opened.into())
            }
            Err(refusal) => Either::B(refusal),
        }
    }

    /// Drop the pin once the sink task is done with the buffer, reported by
    /// `free`. False while it may still write.
    pub(super) fn release(&self, env: Env, free: bool) -> bool {
        if free && let Some(pin) = self.0.get() {
            release_sink_buffer_ref(env, pin);
        }
        free
    }
}

pub(super) struct Lender {
    env: Env,
    sab: JsTypedArray,
    pin: SinkBufferRef,
}

impl Lender {
    /// Pin the buffer and build the ring over it. A refusal unpins it.
    pub(super) fn lend(
        self,
        options: &ResolvedSinkOptions,
        producer: &Arc<Producer>,
    ) -> Result<SinkLease<impl FnOnce() + Send + use<>>, String> {
        let Self { env, sab, pin } = self;
        let sab_ref = CountedRef::new(env, &sab)
            .map_err(|_| "E_SINK_INTERNAL: buffer reference failed".to_string())?;
        *pin.lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(sab_ref);
        let lease = ring_over(env, sab, options).and_then(|ring| {
            // The task's exit callback: queued from the task once it has
            // stopped writing, run on the JS thread, where the pin can be
            // dropped. Unref'd so an idle callback never holds the event loop
            // open.
            let on_exit = teardown::register(env, Arc::clone(producer), Arc::clone(&pin))
                .map_err(|_| "E_SINK_INTERNAL: buffer release callback failed".to_string())?;
            Ok(SinkLease { ring, on_exit })
        });
        if lease.is_err() {
            release_sink_buffer_ref(env, &pin);
        }
        lease
    }
}

/// The ring over `sab`, which the caller has pinned until the ring is gone.
#[expect(
    unsafe_code,
    reason = "SinkRing::init over the pinned SharedArrayBuffer is the one unsafe step, documented at the call"
)]
fn ring_over(
    env: Env,
    sab: JsTypedArray,
    options: &ResolvedSinkOptions,
) -> Result<SinkRing, String> {
    let mut value = sab
        .into_value()
        .map_err(|_| "E_SINK_BAD_BUFFER: not a typed array".to_string())?;
    if value.typedarray_type != TypedArrayType::Uint8 || value.byte_offset != 0 {
        return Err("E_SINK_BAD_BUFFER: expected a Uint8Array view from offset 0".to_string());
    }
    // The sink task writes through a raw pointer for as long as it runs, and
    // the pin keeps the buffer alive but not attached: a plain ArrayBuffer
    // can be transferred or detached under it. Only a SharedArrayBuffer is
    // never detachable.
    match is_detachable(env, &value.arraybuffer) {
        Ok(false) => {}
        Ok(true) => {
            return Err("E_SINK_BAD_BUFFER: expected a view over a SharedArrayBuffer".to_string());
        }
        Err(_) => return Err("E_SINK_INTERNAL: buffer kind check failed".to_string()),
    }
    // napi builds the view from the engine's pointer, which may be null for an
    // empty one; an empty slice still reaches the layout refusal below.
    let view: &mut [u8] = if value.length == 0 {
        &mut []
    } else {
        value.as_mut()
    };
    let len = view.len();
    let base = ring_base(view);
    // SAFETY: the caller's pin holds the buffer until the sink task has
    // exited, and the check above refused every buffer but a
    // SharedArrayBuffer, which cannot be detached. The package allocates it
    // fresh, so it has no other producer; a direct caller that writes into
    // the ring breaks the ring's records, never memory safety.
    unsafe {
        SinkRing::init(
            base,
            len,
            options.data_capacity,
            options.flags,
            options.mode,
        )
    }
}
