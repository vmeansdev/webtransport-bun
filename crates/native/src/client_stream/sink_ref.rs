//! A stream's open read sink, and what opening one needs from the stream.

use super::*;
use crate::read_ownership::ReadOwnership;
use crate::stream_sink::{SinkCounters, SinkStop};
use std::sync::atomic::AtomicU64;
use std::sync::{Arc, Mutex};

pub(crate) struct ActiveSink {
    pub(super) stop: Arc<SinkStop>,
    pub(super) exited: Arc<SinkStop>,
    pub(super) counters: Arc<SinkCounters>,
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
