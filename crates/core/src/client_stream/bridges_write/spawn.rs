//! Spawning write bridges on their runtimes, and the bidi slot share a bridge holds.

use super::*;
use std::sync::Arc;
use tokio::sync::mpsc;

/// Gives a bidi send half's slot share back however its bridge ends.
struct SendSlotShare(SendSlot);

impl Drop for SendSlotShare {
    fn drop(&mut self) {
        release_send_slot(&self.0);
    }
}

pub(in crate::client_stream) fn spawn_bidi_write_bridge_on(
    runtime: BridgeRuntime,
    send_stream: wtransport::SendStream,
    slot: SendSlot,
    write_rx: mpsc::Receiver<StreamCmd>,
    state: WriteErrorSlot,
) {
    let bridge = run_write_bridge(send_stream, write_rx, state);
    runtime.spawn_bridge(async move {
        let _share = SendSlotShare(slot);
        bridge.await;
    });
}

pub(crate) fn spawn_uni_send_bridge(
    engine: &EngineRef,
    owner: u64,
    send_stream: wtransport::SendStream,
    guard: Option<StreamGuard>,
    budget: Option<StreamBudget>,
) -> (mpsc::Sender<StreamCmd>, WriteErrorSlot) {
    let runtime = BridgeRuntime::Server {
        engine: Arc::clone(engine),
        owner,
    };
    spawn_uni_send_bridge_on(runtime, send_stream, guard, budget)
}

pub(crate) fn spawn_uni_send_bridge_on(
    runtime: BridgeRuntime,
    send_stream: wtransport::SendStream,
    guard: Option<StreamGuard>,
    budget: Option<StreamBudget>,
) -> (mpsc::Sender<StreamCmd>, WriteErrorSlot) {
    let (write_tx, write_rx) = mpsc::channel::<StreamCmd>(STREAM_CHANNEL_CAPACITY);
    let state = WriteState::new(runtime.clone());
    let bridge_state = Arc::clone(&state);
    let bridge = run_write_bridge(send_stream, write_rx, bridge_state);
    runtime.spawn_bridge(async move {
        let _guard = guard;
        // Each StreamCmd::Data carries its own reservation via SendChunk.
        drop(budget);
        bridge.await;
    });

    (write_tx, state)
}
