//! Batched delivery of server and client events to the host.

mod backlog;

pub(crate) use backlog::{Backlog, BacklogTaker};

use std::future::Future;
use std::sync::atomic::{AtomicUsize, Ordering};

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

/// Batches a host may hold untaken before the batcher stops draining
/// its channel: one channel's worth of full batches. A stalled event loop
/// then holds at most about twice the channel's events, and producers meet
/// the full channel they already handle (a dropped log event, a session
/// event that waits).
pub(crate) fn backlog_limit(capacity: usize, max_batch: usize) -> usize {
    capacity.div_ceil(max_batch.max(1)).max(1)
}

/// Spawn a task on `runtime` that reads events from a channel of `capacity`
/// slots and delivers them in groups (max_batch items or every flush_ms).
///
/// Before each batch it waits for room in the sink's backlog (see
/// [`backlog_limit`]), so events keep their order and none is dropped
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
    let limit = backlog_limit(capacity, max_batch);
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
                                sink.room(limit).await;
                                sink.deliver(std::mem::take(&mut batch));
                                return;
                            }
                        }
                    }
                    _ = tokio::time::sleep_until(deadline) => break,
                }
            }
            // While the host has a backlog, stop draining: the channel
            // fills and its producers meet their own bound instead.
            sink.room(limit).await;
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
