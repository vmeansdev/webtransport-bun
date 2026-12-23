//! Opening a stream's native read sink, waiting for it to end, and its stats.

mod producer;

pub(crate) use producer::Producer;

use super::*;
use crate::read_ownership::ReadOwnershipState;
use crate::stream_sink::{
    Deframer, ResolvedSinkOptions, SinkClock, SinkCounters, SinkExitGuard, SinkOpened, SinkOptions,
    SinkRing, SinkSource, SinkStats, SinkStop, SinkTaskConfig, clock_now_ns, resolve_sink_options,
    run_sink_task, try_acquire_sink_slot,
};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};

/// The memory a host lends one sink. `on_exit` runs once the sink task has
/// stopped writing; from then on the host may take the memory back.
pub(crate) struct SinkLease<F> {
    pub(super) ring: SinkRing,
    pub(super) on_exit: F,
}

/// Hand the stream's receive half to a sink task writing into the memory
/// `lend` returns. `lend` runs once the stream is claimed; its error refuses
/// the open and leaves the stream readable. A host that must take the memory
/// back early cancels the producer it was given first.
pub(super) fn open_sink<F>(
    ctx: SinkOpenCtx<'_>,
    options: &SinkOptions,
    lend: impl FnOnce(&ResolvedSinkOptions, &Arc<Producer>) -> Result<SinkLease<F>, String>,
) -> Result<SinkOpened, String>
where
    F: FnOnce() + Send + 'static,
{
    if sink_of(ctx.sink).is_some() {
        return Err("E_SINK_ALREADY_OPEN".to_string());
    }
    // A latched terminal means reads already consumed the stream's end; a
    // sink must not open past it (the latch is invisible to the ring).
    if ctx.deferred_terminal.get().is_some() {
        return Err("E_SINK_READ_ACTIVE".to_string());
    }
    let mut resolved = resolve_sink_options(options)?;
    let framing = resolved.framing.take().map(Deframer::new);
    let Some(slot) = try_acquire_sink_slot() else {
        return Err("E_SINK_LIMIT".to_string());
    };
    if let Err(state) = ctx.ownership.try_claim_sink() {
        return Err(match state {
            ReadOwnershipState::DirectReadActive | ReadOwnershipState::Bridged => {
                "E_SINK_READ_ACTIVE"
            }
            ReadOwnershipState::Sink => "E_SINK_ALREADY_OPEN",
            ReadOwnershipState::Deferred | ReadOwnershipState::Consumed => "E_STREAM_RESET",
        }
        .to_string());
    }
    let pending = match ctx.deferred_recv.lock() {
        Ok(mut guard) => guard.take(),
        Err(_) => {
            ctx.ownership.release_sink_claim();
            return Err("E_INTERNAL: deferred stream lock poisoned".to_string());
        }
    };
    let Some((recv_stream, stream_guard)) = pending else {
        // Teardown emptied the slot between the claim and the take.
        ctx.ownership.mark_consumed();
        return Err("E_STREAM_RESET".to_string());
    };
    let producer = Arc::new(Producer::default());
    let SinkLease { ring, on_exit } = match lend(&resolved, &producer) {
        Ok(lease) => lease,
        Err(refusal) => {
            // Put the stream back before releasing the claim, preserving the
            // Deferred => slot-occupied invariant.
            if let Ok(mut guard) = ctx.deferred_recv.lock() {
                *guard = Some((recv_stream, stream_guard));
            }
            ctx.ownership.release_sink_claim();
            return Err(refusal);
        }
    };
    let counters = Arc::new(SinkCounters::default());
    let stop = producer.stop_signal();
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
    });
    // Contain a panic in the task body: `exit` still fires on unwind, so
    // `exited` is never lost and the memory is still given back.
    let runtime = ctx.runtime.get();
    let _entered = runtime.enter();
    crate::panic_guard::spawn_quic_task_scoped(
        crate::panic_guard::PanicScope::LogOnly,
        producer.start(run_sink_task(
            SinkSource::Quic(recv_stream),
            ring,
            config,
            counters,
            stop,
            SinkExitGuard::new(exited, on_exit),
            (stream_guard, slot),
        )),
    );
    if let Ok(mut guard) = ctx.sink.lock() {
        *guard = Some(active);
    }
    Ok(SinkOpened {
        data_capacity: resolved.data_capacity,
        flags: resolved.flags,
        monotonic_anchor_ns: clock_now_ns(SinkClock::Monotonic),
        wall_anchor_ns: clock_now_ns(SinkClock::Wall),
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

/// Whether the host may take the sink's memory back: its task has stopped
/// writing, or no sink was opened. A stop signal alone is not enough.
pub(crate) fn sink_memory_is_free(slot: &Mutex<Option<Arc<ActiveSink>>>) -> bool {
    sink_of(slot).is_none_or(|sink| sink.exited.fired())
}

pub(crate) fn sink_stats_of(slot: &Mutex<Option<Arc<ActiveSink>>>) -> Option<SinkStats> {
    sink_of(slot).map(|sink| SinkStats {
        bytes_in: sink.counters.bytes_in.load(Ordering::Relaxed),
        records: sink.counters.records.load(Ordering::Relaxed),
        pending_partial_bytes: sink.counters.pending_partial_bytes.load(Ordering::Relaxed),
        task_state: sink.counters.task_state.load(Ordering::Acquire),
        exited: sink.exited.fired(),
    })
}
