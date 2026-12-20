//! Shared native stream read-sink open, teardown, and stats routines.

use super::*;
use crate::read_ownership::ReadOwnershipState;
use crate::stream_sink::{
    Deframer, NativeStreamSinkOptions, SinkClock, SinkCounters, SinkExitGuard, SinkRing,
    SinkSource, SinkStop, SinkTaskConfig, StreamSinkOpenInfo, StreamSinkStatsSnapshot,
    clock_now_ns, resolve_sink_options, ring_base, run_sink_task, try_acquire_sink_slot,
};
use napi::threadsafe_function::{ErrorStrategy, ThreadsafeFunction, ThreadsafeFunctionCallMode};
use napi::{Env, JsTypedArray, Result, TypedArrayType};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};

#[expect(
    unsafe_code,
    reason = "SinkRing::init over the pinned SharedArrayBuffer is the one unsafe step, documented at the call"
)]
pub(super) fn open_read_sink_common(
    env: Env,
    sab: JsTypedArray,
    options: NativeStreamSinkOptions,
    ctx: SinkOpenCtx<'_>,
) -> napi::bindgen_prelude::Either<StreamSinkOpenInfo, String> {
    use napi::bindgen_prelude::Either;
    if sink_of(ctx.sink).is_some() {
        return Either::B("E_SINK_ALREADY_OPEN".to_string());
    }
    // A latched terminal means reads already consumed the stream's end; a
    // sink must not open past it (the latch is invisible to the ring).
    if ctx.deferred_terminal.get().is_some() {
        return Either::B("E_SINK_READ_ACTIVE".to_string());
    }
    let mut resolved = match resolve_sink_options(&options) {
        Ok(resolved) => resolved,
        Err(code) => return Either::B(code),
    };
    let framing = resolved.framing.take().map(Deframer::new);
    let Some(slot) = try_acquire_sink_slot() else {
        return Either::B("E_SINK_LIMIT".to_string());
    };
    if let Err(state) = ctx.ownership.try_claim_sink() {
        return Either::B(
            match state {
                ReadOwnershipState::DirectReadActive | ReadOwnershipState::Bridged => {
                    "E_SINK_READ_ACTIVE"
                }
                ReadOwnershipState::Sink => "E_SINK_ALREADY_OPEN",
                ReadOwnershipState::Deferred | ReadOwnershipState::Consumed => "E_STREAM_RESET",
            }
            .to_string(),
        );
    }
    let pending = match ctx.deferred_recv.lock() {
        Ok(mut guard) => guard.take(),
        Err(_) => {
            ctx.ownership.release_sink_claim();
            return Either::B("E_INTERNAL: deferred stream lock poisoned".to_string());
        }
    };
    let Some((recv_stream, stream_guard)) = pending else {
        // Teardown emptied the slot between the claim and the take.
        ctx.ownership.mark_consumed();
        return Either::B("E_STREAM_RESET".to_string());
    };
    // Failure past this point puts the stream back before releasing the
    // claim, preserving the Deferred => slot-occupied invariant.
    let rollback = |recv_stream: wtransport::RecvStream, stream_guard: StreamGuard| {
        if let Ok(mut guard) = ctx.deferred_recv.lock() {
            *guard = Some((recv_stream, stream_guard));
        }
        ctx.ownership.release_sink_claim();
    };
    let sab_ref = match CountedRef::new(env, &sab) {
        Ok(sab_ref) => sab_ref,
        Err(_) => {
            rollback(recv_stream, stream_guard);
            return Either::B("E_SINK_INTERNAL: buffer reference failed".to_string());
        }
    };
    let mut value = match sab.into_value() {
        Ok(value) => value,
        Err(_) => {
            sab_ref.release(env);
            rollback(recv_stream, stream_guard);
            return Either::B("E_SINK_BAD_BUFFER: not a typed array".to_string());
        }
    };
    if value.typedarray_type != TypedArrayType::Uint8 || value.byte_offset != 0 {
        sab_ref.release(env);
        rollback(recv_stream, stream_guard);
        return Either::B(
            "E_SINK_BAD_BUFFER: expected a Uint8Array view from offset 0".to_string(),
        );
    }
    // The sink task writes through a raw pointer for as long as it runs, and
    // the pin below keeps the buffer alive but not attached: a plain
    // ArrayBuffer can be transferred or detached under it. Only a
    // SharedArrayBuffer is never detachable.
    match is_detachable(env, &value.arraybuffer) {
        Ok(false) => {}
        Ok(true) => {
            sab_ref.release(env);
            rollback(recv_stream, stream_guard);
            return Either::B(
                "E_SINK_BAD_BUFFER: expected a view over a SharedArrayBuffer".to_string(),
            );
        }
        Err(_) => {
            sab_ref.release(env);
            rollback(recv_stream, stream_guard);
            return Either::B("E_SINK_INTERNAL: buffer kind check failed".to_string());
        }
    }
    // The task's exit callback: queued from the task once it has stopped
    // writing, run on the JS thread, where the pin can be dropped. Unref'd so
    // an idle callback never holds the event loop open.
    let buffer_ref: SinkBufferRef = Arc::new(Mutex::new(Some(sab_ref)));
    let release_tsfn = match create_sink_release_tsfn(env) {
        Ok(tsfn) => tsfn,
        Err(_) => {
            release_sink_buffer_ref(env, &buffer_ref);
            rollback(recv_stream, stream_guard);
            return Either::B("E_SINK_INTERNAL: buffer release callback failed".to_string());
        }
    };
    // napi builds the view from the engine's pointer, which may be null for an
    // empty one; an empty slice still reaches the layout refusal below.
    let view: &mut [u8] = if value.length == 0 {
        &mut []
    } else {
        value.as_mut()
    };
    let len = view.len();
    let base = ring_base(view);
    // SAFETY: `sab_ref` pins the buffer until the sink task has exited, and
    // the check above refused every buffer but a SharedArrayBuffer, which
    // cannot be detached. The package allocates it fresh, so it has no other
    // producer; a direct caller that writes into the ring breaks the ring's
    // records, never memory safety.
    let ring = match unsafe {
        SinkRing::init(
            base,
            len,
            resolved.data_capacity,
            resolved.flags,
            resolved.mode,
        )
    } {
        Ok(ring) => ring,
        Err(code) => {
            release_sink_buffer_ref(env, &buffer_ref);
            rollback(recv_stream, stream_guard);
            return Either::B(code);
        }
    };
    let counters = Arc::new(SinkCounters::default());
    let stop = Arc::new(SinkStop::new());
    let exited = Arc::new(SinkStop::new());
    let config = SinkTaskConfig {
        clock: resolved.clock,
        framing,
        backpressure_timeout: resolved.backpressure_timeout,
        idle_timeout: resolved.idle_timeout,
        base_offset: ctx.direct_bytes_consumed.load(Ordering::Relaxed),
    };
    let active = Arc::new(ActiveSink {
        stop: Arc::clone(&stop),
        exited: Arc::clone(&exited),
        counters: Arc::clone(&counters),
        buffer_ref: Arc::clone(&buffer_ref),
    });
    let on_exit = move || {
        // NonBlocking on an unbounded queue never waits. A failed call (the
        // event loop is already gone) has nobody left to unref for.
        let _ = release_tsfn.call(buffer_ref, ThreadsafeFunctionCallMode::NonBlocking);
    };
    // Contain a panic in the task body: `exit` still fires on unwind, so
    // `exited` is never lost and the pin is still released.
    let runtime = ctx.runtime.get();
    let _entered = runtime.enter();
    crate::panic_guard::spawn_quic_task_scoped(
        crate::panic_guard::PanicScope::LogOnly,
        run_sink_task(
            SinkSource::Quic(recv_stream),
            ring,
            config,
            counters,
            stop,
            SinkExitGuard::new(exited, on_exit),
            (stream_guard, slot),
        ),
    );
    if let Ok(mut guard) = ctx.sink.lock() {
        *guard = Some(active);
    }
    Either::A(StreamSinkOpenInfo {
        data_capacity: resolved.data_capacity,
        flags: resolved.flags,
        monotonic_anchor_us: clock_now_ns(SinkClock::Monotonic) as f64 / 1000.0,
        wall_anchor_us: clock_now_ns(SinkClock::Wall) as f64 / 1000.0,
    })
}

/// Await the sink task's exit, bounded. Never rejects; false = still
/// running at the deadline.
pub(super) async fn wait_sink_exit(sink: Arc<ActiveSink>, timeout_ms: f64) -> bool {
    let deadline =
        tokio::time::Instant::now() + std::time::Duration::from_millis(timeout_ms.max(0.0) as u64);
    loop {
        if sink.exited.fired() {
            return true;
        }
        let notified = sink.exited.notify.notified();
        tokio::pin!(notified);
        notified.as_mut().enable();
        if sink.exited.fired() {
            return true;
        }
        tokio::select! {
            _ = &mut notified => {}
            _ = tokio::time::sleep_until(deadline) => return sink.exited.fired(),
        }
    }
}

pub(super) fn sink_release_buffer_common(env: Env, slot: &Mutex<Option<Arc<ActiveSink>>>) -> bool {
    release_after_exit(slot, |pin| release_sink_buffer_ref(env, pin))
}

pub(super) fn release_after_exit(
    slot: &Mutex<Option<Arc<ActiveSink>>>,
    release: impl FnOnce(&SinkBufferRef),
) -> bool {
    let Some(sink) = sink_of(slot) else {
        return true;
    };
    if !sink.exited.fired() {
        return false;
    }
    release(&sink.buffer_ref);
    true
}

/// The JS function a threadsafe function needs as its target; the native-side
/// callback does the work, so this does nothing (returns undefined).
#[expect(
    unsafe_code,
    reason = "a threadsafe function needs a raw N-API callback as its JS target; it touches nothing"
)]
unsafe extern "C" fn sink_release_noop(
    _env: napi::sys::napi_env,
    _info: napi::sys::napi_callback_info,
) -> napi::sys::napi_value {
    std::ptr::null_mut()
}

/// A threadsafe no-op JS function whose native-side callback unrefs the sink
/// buffer pin passed as its value.
pub(super) fn create_sink_release_tsfn(
    env: Env,
) -> Result<ThreadsafeFunction<SinkBufferRef, ErrorStrategy::Fatal>> {
    let noop = env.create_function("wtSinkRelease", sink_release_noop)?;
    let mut tsfn: ThreadsafeFunction<SinkBufferRef, ErrorStrategy::Fatal> = noop
        .create_threadsafe_function(
            0,
            |ctx: napi::threadsafe_function::ThreadSafeCallContext<SinkBufferRef>| {
                release_sink_buffer_ref(ctx.env, &ctx.value);
                Ok(Vec::<napi::JsUnknown>::new())
            },
        )?;
    tsfn.unref(&env)?;
    Ok(tsfn)
}

pub(super) fn sink_stats_common(
    slot: &Mutex<Option<Arc<ActiveSink>>>,
) -> Option<StreamSinkStatsSnapshot> {
    sink_of(slot).map(|sink| StreamSinkStatsSnapshot {
        bytes_in: sink.counters.bytes_in.load(Ordering::Relaxed) as f64,
        records: sink.counters.records.load(Ordering::Relaxed) as f64,
        pending_partial_bytes: sink.counters.pending_partial_bytes.load(Ordering::Relaxed) as f64,
        task_state: sink.counters.task_state.load(Ordering::Acquire),
        exited: sink.exited.fired(),
    })
}
