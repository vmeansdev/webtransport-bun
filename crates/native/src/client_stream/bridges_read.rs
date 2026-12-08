//! Background read-bridge tasks for bidi and uni receive streams.

use super::*;
use crate::stream_fault::StreamFault;
use std::sync::{Arc, Mutex};
use tokio::sync::{mpsc, oneshot, OwnedSemaphorePermit};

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
                res = recv_stream.read(&mut buf) => {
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

pub(super) fn spawn_uni_recv_bridge_on_with_permit(
    rt: &tokio::runtime::Runtime,
    mut recv_stream: wtransport::RecvStream,
    guard: Option<StreamGuard>,
    budget: Option<StreamBudget>,
    bridge_permit: Option<OwnedSemaphorePermit>,
) -> (
    mpsc::Receiver<StreamChunk>,
    oneshot::Sender<u32>,
    Option<ReadErrorSlot>,
) {
    let (read_tx, read_rx) = mpsc::channel::<StreamChunk>(STREAM_CHANNEL_CAPACITY);
    let (stop_tx, stop_rx) = oneshot::channel::<u32>();
    let read_error_slot: ReadErrorSlot = Arc::new(Mutex::new(None));

    let read_error_slot_clone = Arc::clone(&read_error_slot);
    rt.spawn(async move {
        let _bridge_permit = bridge_permit;
        let _guard = guard;
        let mut buf = vec![0u8; STREAM_READ_BUFFER_BYTES];
        let mut stop_rx = stop_rx;
        loop {
            let _probe_select = await_probe::enter(&await_probe::BRIDGE_SELECT);
            tokio::select! {
                res = recv_stream.read(&mut buf) => {
                    match res {
                        Ok(Some(n)) => {
                            let sz = n as u64;
                            if let Some(ref b) = budget {
                                // A chunk larger than the per-stream budget can
                                // never be reserved: stop the stream instead of
                                // parking forever (see bidi recv bridge).
                                if should_reset_on_oversized_chunk(sz, &budget) {
                                    recv_stream.stop(0);
                                    if let Ok(mut g) = read_error_slot_clone.lock() {
                                        if g.is_none() {
                                            *g = Some(StreamFault::Code("E_STREAM_RESET"));
                                        }
                                    }
                                    break;
                                }
                                // Bounded backpressure park: if the byte budget is
                                // momentarily full (slow consumer), wait for a
                                // read() to release capacity — QUIC flow control
                                // pushes back on the sender meanwhile — but give up
                                // after backpressure_timeout_ms: an abandoned
                                // reader frees no capacity, and an unbounded park
                                // pinned the handle and this bridge forever.
                                // `stop_rx` still aborts promptly. On the Reserved
                                // arm the budget is reserved exactly once.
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
                            let chunk = StreamChunk::new(buf[..n].to_vec(), budget.clone(), sz);
                            // Bounded send (chunk drops on the stop branch or send
                            // failure, releasing its reservation via Drop — no
                            // manual release needed).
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
