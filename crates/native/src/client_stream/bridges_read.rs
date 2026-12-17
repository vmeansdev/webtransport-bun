//! Background read-bridge tasks for bidi and uni receive streams.

use super::bridges_write::panic_owner;
use super::*;
use crate::panic_guard::panic_point;
use crate::stream_fault::StreamFault;
use std::sync::{Arc, Mutex};
use tokio::sync::{mpsc, oneshot, OwnedSemaphorePermit};

/// Keep reset codes in wire space until StreamFault distinguishes a raw
/// WT_SESSION_GONE from the same number sent as an application reset.
/// RecvStream::read would unmap the application code too early.
pub(super) async fn read_wire(
    stream: &mut wtransport::RecvStream,
    buf: &mut [u8],
) -> std::result::Result<Option<usize>, wtransport::error::StreamReadError> {
    stream.quic_stream_mut().read(buf).await.map_err(Into::into)
}

/// What one read bridge owns. A bridge that ends by panicking would otherwise
/// look like a clean end: its reader would take the closed channel for EOF.
struct ReadBridge {
    recv_stream: wtransport::RecvStream,
    read_tx: mpsc::Sender<StreamChunk>,
    fault: ReadErrorSlot,
    ended: bool,
}

impl ReadBridge {
    fn stop(&mut self, code: u32) {
        let mapped = wtransport::proto::application_error::remap(code).into_inner();
        if let Ok(mapped) = wtransport::quinn::VarInt::from_u64(mapped) {
            let _ = self.recv_stream.quic_stream_mut().stop(mapped);
        }
    }

    /// The first failure sticks.
    fn record(&self, fault: StreamFault) {
        if let Ok(mut slot) = self.fault.lock() {
            slot.get_or_insert(fault);
        }
    }
}

impl Drop for ReadBridge {
    /// Runs before the fields drop, so the reader finds the fault when the
    /// channel closes.
    fn drop(&mut self) {
        if self.ended {
            return;
        }
        self.record(StreamFault::Code("E_INTERNAL"));
        self.stop(0);
        crate::runtime_events::report_stderr!(
            "webtransport-native: stream read task panicked (contained)"
        );
    }
}

pub(super) fn spawn_recv_bridge_on_with_permit(
    rt: &tokio::runtime::Runtime,
    recv_stream: wtransport::RecvStream,
    guard: Option<StreamGuard>,
    budget: Option<StreamBudget>,
    bridge_permit: Option<OwnedSemaphorePermit>,
) -> ReadBridgeParts {
    let (read_tx, read_rx) = mpsc::channel::<StreamChunk>(STREAM_CHANNEL_CAPACITY);
    let (stop_tx, stop_rx) = oneshot::channel::<u32>();
    let read_error_slot: ReadErrorSlot = Arc::new(Mutex::new(None));
    let read_budget = budget;
    let bridge = ReadBridge {
        recv_stream,
        read_tx,
        fault: Arc::clone(&read_error_slot),
        ended: false,
    };
    rt.spawn(async move {
        let _bridge_permit = bridge_permit;
        let _guard = guard;
        // Dropped before the slot guard above: the fault goes first.
        let mut bridge = bridge;
        let mut buf = vec![0u8; STREAM_READ_BUFFER_BYTES];
        let mut stop_rx = stop_rx;
        loop {
            let _probe_select = await_probe::enter(&await_probe::BRIDGE_SELECT);
            tokio::select! {
                res = read_wire(&mut bridge.recv_stream, &mut buf) => {
                    match res {
                        Ok(Some(n)) => {
                            panic_point(panic_owner(&*bridge.fault), "read");
                            let sz = n as u64;
                            if let Some(ref b) = read_budget {
                                if should_reset_on_oversized_chunk(sz, &read_budget) {
                                    bridge.stop(0);
                                    bridge.record(StreamFault::Code("E_STREAM_RESET"));
                                    break;
                                }
                                // Bounded backpressure park (see reserve_for_recv):
                                // an abandoned reader must not pin this bridge, the
                                // pending read(), or the handle forever.
                                match reserve_for_recv(b, sz, &mut stop_rx).await {
                                    RecvReserveOutcome::Reserved => {}
                                    RecvReserveOutcome::TimedOut => {
                                        bridge.stop(0);
                                        bridge.record(StreamFault::Code("E_BACKPRESSURE_TIMEOUT"));
                                        break;
                                    }
                                    RecvReserveOutcome::Stopped(code) => {
                                        if let Some(c) = code {
                                            bridge.stop(c);
                                        }
                                        break;
                                    }
                                }
                            }
                            let chunk = StreamChunk::new(buf[..n].to_vec(), read_budget.clone(), sz);
                            // Bounded send: a full read channel with an abandoned
                            // reader must not park this bridge forever either. On
                            // the stop branch the chunk drops here, releasing its
                            // reservation via Drop.
                            let _probe_send = await_probe::enter(&await_probe::BRIDGE_SEND);
                            tokio::select! {
                                sent = bridge.read_tx.send(chunk) => {
                                    if sent.is_err() {
                                        break;
                                    }
                                }
                                code = &mut stop_rx => {
                                    if let Ok(c) = code {
                                        bridge.stop(c);
                                    }
                                    break;
                                }
                            }
                        }
                        Ok(None) => break,
                        Err(e) => {
                            bridge.record(StreamFault::from_read(&e));
                            break;
                        }
                    }
                }
                code = &mut stop_rx => {
                    if let Ok(c) = code {
                        bridge.stop(c);
                    }
                    break;
                }
            }
        }
        bridge.ended = true;
    });
    (read_rx, stop_tx, Some(read_error_slot))
}
