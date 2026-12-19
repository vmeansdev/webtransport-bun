//! Batched delivery of server and client events to JS callbacks.

use crate::close_info::LogEvent;
use crate::runtime_events::report_tsfn_status;
use crate::tsfn_slot::{Abandon, TsfnSlot};
use napi::threadsafe_function::{
    ErrorStrategy, ThreadSafeCallContext, ThreadsafeFunction, ThreadsafeFunctionCallMode,
};
use std::future::Future;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

/// Where an event batcher hands its batches.
pub(crate) trait EventSink<T>: Send + 'static {
    fn deliver(&mut self, batch: Vec<T>);

    /// Resolves once a batch may be handed over: fewer than `limit` earlier
    /// ones are still waiting to be taken.
    fn room(&self, _limit: usize) -> impl Future<Output = ()> + Send + '_ {
        std::future::ready(())
    }
}

impl<T, F: FnMut(Vec<T>) + Send + 'static> EventSink<T> for F {
    fn deliver(&mut self, batch: Vec<T>) {
        self(batch)
    }
}

/// Batches handed to a JS callback that the JS thread has not taken yet.
/// napi's queue behind a callback created with no size limit is unbounded,
/// so this count is what keeps a stalled event loop from growing it.
struct TsfnBacklog {
    pending: AtomicUsize,
    /// The JS side is gone: what is pending is never taken, so nobody waits.
    gone: AtomicBool,
    taken: tokio::sync::Notify,
}

impl TsfnBacklog {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            pending: AtomicUsize::new(0),
            gone: AtomicBool::new(false),
            taken: tokio::sync::Notify::new(),
        })
    }

    fn pending(&self) -> usize {
        self.pending.load(Ordering::Acquire)
    }

    fn queued(&self) {
        self.pending.fetch_add(1, Ordering::AcqRel);
    }

    fn taken(&self) {
        self.pending.fetch_sub(1, Ordering::AcqRel);
        self.taken.notify_waiters();
    }

    fn close(&self) {
        self.gone.store(true, Ordering::Release);
        self.taken.notify_waiters();
    }

    async fn room(&self, limit: usize) {
        loop {
            let taken = self.taken.notified();
            tokio::pin!(taken);
            taken.as_mut().enable();
            if self.gone.load(Ordering::Acquire) || self.pending() < limit {
                return;
            }
            taken.await;
        }
    }
}

/// The JS thread's share of a backlog, owned by the callback's converter:
/// each conversion takes one batch, and napi dropping the converter when it
/// finalizes the callback (or tears down its environment, leaving queued
/// batches unconverted) ends every wait.
struct BacklogTaker(Arc<TsfnBacklog>);

impl Drop for BacklogTaker {
    fn drop(&mut self) {
        self.0.close();
    }
}

/// The callback and its backlog, shared with the cleanup hook of the
/// environment the callback belongs to.
pub(crate) struct SinkCallback<T: 'static> {
    tsfn: TsfnSlot<ThreadsafeFunction<Vec<T>, ErrorStrategy::Fatal>>,
    backlog: Arc<TsfnBacklog>,
}

impl<T: 'static> Abandon for SinkCallback<T> {
    /// Nothing is taken once the environment is gone, so a batcher waiting
    /// for room stops waiting too.
    fn abandon(&self) {
        self.tsfn.take_back();
        self.backlog.close();
    }
}

/// A JS callback that receives each batch as one array argument.
pub(crate) struct TsfnSink<T: 'static> {
    callback: Arc<SinkCallback<T>>,
}

impl<T: 'static> TsfnSink<T> {
    /// What the callback's environment takes back at its teardown.
    pub(crate) fn abandon_handle(&self) -> Arc<dyn Abandon> {
        Arc::clone(&self.callback) as Arc<dyn Abandon>
    }
}

impl<T: 'static> Drop for TsfnSink<T> {
    /// Released with the batcher, even while the cleanup hook still holds
    /// the slot: an unreleased callback keeps the host's event loop alive.
    fn drop(&mut self) {
        self.callback.tsfn.release();
    }
}

impl<T: Send + 'static> EventSink<T> for TsfnSink<T> {
    fn deliver(&mut self, batch: Vec<T>) {
        let status = hand_over(&self.callback.backlog, || {
            self.callback
                .tsfn
                .with(|tsfn| tsfn.call(batch, ThreadsafeFunctionCallMode::NonBlocking))
                .unwrap_or(napi::Status::Closing)
        });
        report_tsfn_status("event batch", status);
    }

    fn room(&self, limit: usize) -> impl Future<Output = ()> + Send + '_ {
        self.callback.backlog.room(limit)
    }
}

/// Count a batch into `backlog` before napi can hand it to the JS thread,
/// and out again when napi refused it: a refused batch is never taken.
fn hand_over(backlog: &TsfnBacklog, call: impl FnOnce() -> napi::Status) -> napi::Status {
    backlog.queued();
    let status = call();
    if status != napi::Status::Ok {
        backlog.taken();
    }
    status
}

/// Wrap `callback` so each batch arrives as an array of what `convert` makes
/// of its events.
pub(crate) fn tsfn_sink<T: 'static>(
    callback: &napi::JsFunction,
    what: &str,
    mut convert: impl FnMut(&napi::Env, &T) -> napi::Result<napi::JsObject> + Send + 'static,
) -> napi::Result<TsfnSink<T>> {
    let backlog = TsfnBacklog::new();
    let taker = BacklogTaker(Arc::clone(&backlog));
    let tsfn = callback
        .create_threadsafe_function(0, move |ctx: ThreadSafeCallContext<Vec<T>>| {
            taker.0.taken();
            let mut arr = ctx.env.create_array_with_length(ctx.value.len())?;
            for (i, event) in ctx.value.iter().enumerate() {
                arr.set_element(i as u32, convert(&ctx.env, event)?)?;
            }
            Ok(vec![arr])
        })
        .map_err(|e| {
            napi::Error::from_reason(format!(
                "E_INTERNAL: failed to create {what} callback bridge: {e}"
            ))
        })?;
    Ok(TsfnSink {
        callback: Arc::new(SinkCallback {
            tsfn: TsfnSlot::new(tsfn),
            backlog,
        }),
    })
}

/// The JS side of a log callback, server or client: each batch arrives as an
/// array of `{ level, msg, sessionId?, peerIp?, peerPort? }`.
pub(crate) fn log_callback_bridge(log_fn: &napi::JsFunction) -> napi::Result<TsfnSink<LogEvent>> {
    tsfn_sink(log_fn, "log", |env, le: &LogEvent| {
        let mut evt = env.create_object()?;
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
        Ok(evt)
    })
}

/// Batches a JS callback may hold untaken before the batcher stops draining
/// its channel: one channel's worth of full batches. A stalled event loop
/// then holds at most about twice the channel's events, and producers meet
/// the full channel they already handle (a dropped log event, a session
/// event that waits).
pub(crate) fn tsfn_backlog_limit(capacity: usize, max_batch: usize) -> usize {
    capacity.div_ceil(max_batch.max(1)).max(1)
}

/// Spawn a task on `runtime` that reads events from a channel of `capacity`
/// slots and delivers them in groups (max_batch items or every flush_ms).
///
/// Before each batch it waits for room in the sink's backlog (see
/// [`tsfn_backlog_limit`]), so events keep their order and none is dropped
/// here. The task, and with it `sink` and whatever it owns, ends once every
/// sender is gone and the queue is flushed.
pub(crate) fn spawn_event_batcher<T: Send + 'static>(
    runtime: &tokio::runtime::Handle,
    capacity: usize,
    max_batch: usize,
    flush_ms: u64,
    mut sink: impl EventSink<T>,
) -> tokio::sync::mpsc::Sender<T> {
    let (tx, mut rx) = tokio::sync::mpsc::channel::<T>(capacity);
    let backlog_limit = tsfn_backlog_limit(capacity, max_batch);
    let live = LiveEventBatcher::new();
    // Each pass delivers its batch before it reads again, so a closed channel
    // leaves either nothing or the batch the inner loop was still collecting.
    let run = async move {
        let mut batch = Vec::with_capacity(max_batch);
        while let Some(first) = rx.recv().await {
            batch.push(first);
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
                                sink.room(backlog_limit).await;
                                sink.deliver(std::mem::take(&mut batch));
                                return;
                            }
                        }
                    }
                    _ = tokio::time::sleep_until(deadline) => break,
                }
            }
            // While the JS side has a backlog, stop draining: the channel
            // fills and its producers meet their own bound instead.
            sink.room(backlog_limit).await;
            sink.deliver(std::mem::take(&mut batch));
            batch = Vec::with_capacity(max_batch);
        }
    };
    runtime.spawn(async move {
        run.await;
        // After `run` (and the sink it owned) is gone.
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
