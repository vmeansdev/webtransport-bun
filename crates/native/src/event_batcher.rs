//! Batched delivery of server and client events to JS callbacks.

use crate::close_info::LogEvent;
use crate::runtime_events::report_tsfn_status;
use std::sync::atomic::{AtomicUsize, Ordering};

/// The JS side of a log callback, server or client: each batch arrives as an
/// array of `{ level, msg, sessionId?, peerIp?, peerPort? }`.
pub(crate) fn log_callback_bridge(
    log_fn: &napi::JsFunction,
) -> napi::Result<
    napi::threadsafe_function::ThreadsafeFunction<
        Vec<LogEvent>,
        napi::threadsafe_function::ErrorStrategy::Fatal,
    >,
> {
    log_fn
        .create_threadsafe_function(
            0,
            |ctx: napi::threadsafe_function::ThreadSafeCallContext<Vec<LogEvent>>| {
                let mut arr = ctx.env.create_array_with_length(ctx.value.len())?;
                for (i, le) in ctx.value.iter().enumerate() {
                    let mut evt = ctx.env.create_object()?;
                    evt.set("level", le.level.as_str())?;
                    evt.set("msg", le.msg.as_str())?;
                    if let Some(ref sid) = le.session_id {
                        evt.set("sessionId", sid.as_str())?;
                    }
                    if let Some(ref ip) = le.peer_ip {
                        evt.set("peerIp", ip.as_str())?;
                    }
                    if let Some(p) = le.peer_port {
                        evt.set("peerPort", p)?;
                    }
                    arr.set_element(i as u32, evt)?;
                }
                Ok(vec![arr])
            },
        )
        .map_err(|e| {
            napi::Error::from_reason(format!(
                "E_INTERNAL: failed to create log callback bridge: {}",
                e
            ))
        })
}

/// Delivery for [`spawn_event_batcher`]: hand each batch to a JS callback.
pub(crate) fn deliver_to_tsfn<T: 'static>(
    tsfn: napi::threadsafe_function::ThreadsafeFunction<
        Vec<T>,
        napi::threadsafe_function::ErrorStrategy::Fatal,
    >,
) -> impl FnMut(Vec<T>) + Send + 'static {
    move |batch| {
        let status = tsfn.call(
            batch,
            napi::threadsafe_function::ThreadsafeFunctionCallMode::NonBlocking,
        );
        report_tsfn_status("event batch", status);
    }
}

/// Spawn a task on `runtime` that reads events from a channel of `capacity`
/// slots and delivers them in groups (max_batch items or every flush_ms).
///
/// The task, and with it `deliver` and whatever it owns, ends once every
/// sender is gone and the queue is flushed.
pub(crate) fn spawn_event_batcher<T: Send + 'static>(
    runtime: &tokio::runtime::Handle,
    capacity: usize,
    max_batch: usize,
    flush_ms: u64,
    mut deliver: impl FnMut(Vec<T>) + Send + 'static,
) -> tokio::sync::mpsc::Sender<T> {
    let (tx, mut rx) = tokio::sync::mpsc::channel::<T>(capacity);
    let live = LiveEventBatcher::new();
    let run = async move {
        let mut batch = Vec::with_capacity(max_batch);
        loop {
            if batch.is_empty() {
                match rx.recv().await {
                    Some(e) => batch.push(e),
                    None => break,
                }
            }
            let deadline =
                tokio::time::Instant::now() + tokio::time::Duration::from_millis(flush_ms);
            loop {
                if batch.len() >= max_batch {
                    break;
                }
                tokio::select! {
                    event = rx.recv() => {
                        match event {
                            Some(e) => batch.push(e),
                            None => {
                                deliver(std::mem::take(&mut batch));
                                return;
                            }
                        }
                    }
                    _ = tokio::time::sleep_until(deadline) => break,
                }
            }
            if !batch.is_empty() {
                deliver(std::mem::take(&mut batch));
                batch = Vec::with_capacity(max_batch);
            }
        }
        if !batch.is_empty() {
            deliver(batch);
        }
    };
    runtime.spawn(async move {
        run.await;
        // After `run` (and the delivery it owned) is gone.
        drop(live);
    });
    tx
}

static LIVE_EVENT_BATCHERS: AtomicUsize = AtomicUsize::new(0);

/// Event batcher tasks not yet ended, server and client alike.
pub(crate) fn live_event_batchers() -> usize {
    LIVE_EVENT_BATCHERS.load(Ordering::Acquire)
}

struct LiveEventBatcher;

impl LiveEventBatcher {
    fn new() -> Self {
        LIVE_EVENT_BATCHERS.fetch_add(1, Ordering::AcqRel);
        Self
    }
}

impl Drop for LiveEventBatcher {
    fn drop(&mut self) {
        LIVE_EVENT_BATCHERS.fetch_sub(1, Ordering::AcqRel);
    }
}

#[cfg(test)]
#[path = "event_batcher_tests.rs"]
mod tests;
