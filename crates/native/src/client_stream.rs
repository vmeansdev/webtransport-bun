//! Stream handles: bridge wtransport QUIC streams to napi async read/write.

mod bidi_handle;
mod bidi_init;
mod bidi_lifecycle;
mod bidi_napi;
mod bidi_read;
mod bidi_write;
mod bridge_end;
mod bridges_read;
mod bridges_write;
mod budget;
mod chunk;
mod discard;
mod guard;
mod idle_send;
mod probe;
mod read_batch;
mod read_direct;
mod read_single;
mod send_admission;
mod send_admission_server;
mod send_budget;
mod sink_napi;
mod sink_open;
mod sink_ref;
mod state;
mod uni_recv_handle;
mod uni_recv_init;
mod uni_recv_napi;
mod uni_recv_ops;
mod uni_recv_read;
mod uni_send_handle;
mod uni_send_napi;
mod write_admit;
mod write_chunk;
mod write_error;
mod write_gate;

#[cfg(test)]
mod bridge_fault_tests;
#[cfg(test)]
mod bridge_panic_tests;
#[cfg(test)]
mod bridge_release_tests;
#[cfg(test)]
mod client_stream_tests;
#[cfg(test)]
mod core_tests;
#[cfg(test)]
mod send_admission_server_tests;
#[cfg(test)]
mod send_admission_tests;
#[cfg(test)]
mod send_budget_tests;
#[cfg(test)]
mod write_admit_tests;

use crate::engine::EngineRef;
#[cfg(test)]
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use tokio::runtime::Handle;

pub use bidi_handle::BidiStream;
pub use bidi_napi::ClientBidiStreamHandle;
pub(crate) use bridges_write::{spawn_uni_send_bridge, spawn_uni_send_bridge_on};
pub use budget::{BudgetDirection, BudgetSlot, DeferredStreamBudgetConfig, StreamBudget};
#[cfg(test)]
pub(crate) use chunk::STREAM_BATCH_MAX_BYTES;
pub use chunk::{CoalescedChunks, StreamChunk};
pub(crate) use discard::{
    DEFERRED_READ_BRIDGE_CAPACITY, STREAM_READ_BUFFER_BYTES, await_probe, discard_recv_stream,
    discard_recv_stream_zero_copy,
};
pub use guard::{StreamGuard, StreamKind};
pub(crate) use guard::{open_with_credit, refuse_peer_bidi};
pub(crate) use send_admission::StreamSendLine;
pub(crate) use send_admission_server::ServerSendLine;
pub use sink_napi::sink_buffer_refs_live_for_tests;
pub(crate) use sink_open::{Producer, SinkLease, sink_memory_is_free, sink_stats_of};
pub(crate) use sink_ref::ActiveSink;
pub(crate) use state::StreamCmd;
pub use state::WriteState;
pub use uni_recv_handle::UniRecvStream;
pub use uni_recv_napi::ClientUniRecvHandle;
pub use uni_send_handle::UniSendStream;
pub use uni_send_napi::ClientUniSendHandle;
pub use write_chunk::WriteChunk;

use bidi_handle::BidiStreamCore;
use bridges_read::{bridge_claim_refused, spawn_recv_bridge_on_with_permit};
use bridges_write::spawn_bidi_write_bridge_on;
use budget::{RecvReserveOutcome, reserve_for_recv};
use chunk::{ReadHold, poll_once, resolve_batch_budget};
use discard::{
    BUDGET_POLL_INTERVAL, ReadBridgeSlots, STREAM_CHANNEL_CAPACITY,
    acquire_deferred_read_bridge_permit, end_unfinished_lazy_send, install_read_bridge,
    installed_budget, mark_abandoned_receive, should_reset_on_oversized_chunk,
    stop_undelivered_receive,
};
use idle_send::read_ended_receive_half;
use read_batch::{
    BatchStep, BridgeReadCtx, DirectReadCtx, TerminalLatch, classify_batch_poll, read_bridge_batch,
};
use read_direct::read_deferred_direct_batch;
use sink_open::{open_sink, wait_sink_exit};
use sink_ref::{SinkOpenCtx, fire_sink_stop, sink_of};
use state::{
    LazySend, ReadBridgeParts, ReadErrorSlot, SendSlot, WriteErrorSlot, abortable,
    admission_deadline, ended_half_error, enqueue_before, release_send_slot,
};
use uni_recv_handle::UniRecvCore;
use write_admit::{WriteTarget, admit_write};

#[cfg(test)]
use bridges_write::run_write_bridge;
#[cfg(test)]
use idle_send::watch_lazy_send_stop;
#[cfg(test)]
use state::SendAbort;

/// Which of an engine's runtimes a handle's lazily-created bridges spawn on. A
/// server handle names the server whose close abort phase aborts its bridges.
#[derive(Clone)]
pub enum BridgeRuntime {
    Server { engine: EngineRef, owner: u64 },
    Client { engine: EngineRef },
}

impl BridgeRuntime {
    pub(super) fn get(&self) -> &Handle {
        match self {
            Self::Server { engine, .. } => engine.server_runtime(),
            Self::Client { engine } => engine.client_runtime(),
        }
    }

    pub(super) fn engine(&self) -> &EngineRef {
        match self {
            Self::Server { engine, .. } | Self::Client { engine } => engine,
        }
    }

    /// Spawn a read or write bridge. Server bridges are registered with their
    /// owner so close can abort them; client bridges end with their session.
    pub(super) fn spawn_bridge<F>(&self, bridge: F)
    where
        F: std::future::Future<Output = ()> + Send + 'static,
    {
        match self {
            Self::Server { engine, owner } => engine.bridges.spawn(self.get(), *owner, bridge),
            Self::Client { .. } => drop(self.get().spawn(bridge)),
        }
    }

    #[cfg(test)]
    pub(crate) fn server_for_tests(owner: u64) -> Self {
        Self::Server {
            engine: Arc::clone(crate::engine::for_tests()),
            owner,
        }
    }

    #[cfg(test)]
    pub(crate) fn client_for_tests() -> Self {
        Self::Client {
            engine: Arc::clone(crate::engine::for_tests()),
        }
    }
}

pub(super) static LIVE_BIDI_HANDLES: AtomicUsize = AtomicUsize::new(0);
pub(super) static LIVE_UNI_SEND_HANDLES: AtomicUsize = AtomicUsize::new(0);
pub(super) static LIVE_UNI_RECV_HANDLES: AtomicUsize = AtomicUsize::new(0);

pub(crate) fn live_native_stream_handles() -> (usize, usize, usize) {
    (
        LIVE_BIDI_HANDLES.load(Ordering::Relaxed),
        LIVE_UNI_SEND_HANDLES.load(Ordering::Relaxed),
        LIVE_UNI_RECV_HANDLES.load(Ordering::Relaxed),
    )
}
