//! Background read-bridge tasks for bidi and uni receive streams.

use super::*;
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

pub(super) fn spawn_recv_bridge_on_with_permit(
    rt: &tokio::runtime::Runtime,
    mut recv_stream: wtransport::RecvStream,
    guard: Option<StreamGuard>,
    budget: Option<StreamBudget>,
    bridge_permit: Option<OwnedSemaphorePermit>,
) -> ReadBridgeParts {
    let (read_tx, read_rx) = mpsc::channel::<StreamChunk>(STREAM_CHANNEL_CAPACITY);
    let (stop_tx, stop_rx) = oneshot::channel::<u32>();
    let read_error_slot: ReadErrorSlot = Arc::new(Mutex::new(None));
    let read_budget = budget;
    let read_error_slot_clone = Arc::clone(&read_error_slot);
    rt.spawn(async move {
        let _bridge_permit = bridge_permit;
        let _guard = guard;
        let mut buf = vec![0u8; STREAM_READ_BUFFER_BYTES];
        let mut stop_rx = stop_rx;
        loop {
            let _probe_select = await_probe::enter(&await_probe::BRIDGE_SELECT);
            tokio::select! {
                res = read_wire(&mut recv_stream, &mut buf) => {
                    match res {
                        Ok(Some(n)) => {
                            let sz = n as u64;
                            if let Some(ref b) = read_budget {
                                if should_reset_on_oversized_chunk(sz, &read_budget) {
                                    recv_stream.stop(0);
                                    if let Ok(mut g) = read_error_slot_clone.lock() {
                                        if g.is_none() {
                                            *g = Some(StreamFault::Code("E_STREAM_RESET"));
                                        }
                                    }
                                    break;
                                }
                                // Bounded backpressure park (see reserve_for_recv):
                                // an abandoned reader must not pin this bridge, the
                                // pending read(), or the handle forever.
                                match reserve_for_recv(b, sz, &mut stop_rx).await {
                                    RecvReserveOutcome::Reserved => {}
                                    RecvReserveOutcome::TimedOut => {
                                        recv_stream.stop(0);
                                        if let Ok(mut g) = read_error_slot_clone.lock() {
                                            if g.is_none() {
                                                *g = Some(StreamFault::Code(
                                                    "E_BACKPRESSURE_TIMEOUT",
                                                ));
                                            }
                                        }
                                        break;
                                    }
                                    RecvReserveOutcome::Stopped(code) => {
                                        if let Some(c) = code {
                                            recv_stream.stop(c);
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
                                sent = read_tx.send(chunk) => {
                                    if sent.is_err() {
                                        break;
                                    }
                                }
                                code = &mut stop_rx => {
                                    if let Ok(c) = code {
                                        recv_stream.stop(c);
                                    }
                                    break;
                                }
                            }
                        }
                        Ok(None) => break,
                        Err(e) => {
                            if let Ok(mut guard) = read_error_slot_clone.lock() {
                                if guard.is_none() {
                                    *guard = Some(StreamFault::from_read(&e));
                                }
                            }
                            break;
                        }
                    }
                }
                code = &mut stop_rx => {
                    if let Ok(c) = code {
                        recv_stream.stop(c);
                    }
                    break;
                }
            }
        }
    });
    (read_rx, stop_tx, Some(read_error_slot))
}
