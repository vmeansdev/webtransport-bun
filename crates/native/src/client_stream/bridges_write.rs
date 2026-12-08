//! Background write-bridge tasks for bidi and uni send streams.

use super::*;
use crate::stream_fault::StreamFault;
use crate::RUNTIME;
use std::sync::Arc;
use tokio::sync::mpsc;

pub(super) async fn finish_send_stream(
    send_stream: &mut wtransport::SendStream,
) -> std::result::Result<(), StreamFault> {
    send_stream
        .finish()
        .await
        .map_err(|error| StreamFault::from_write(&error))
}

/// Drive one stream's write half until it finishes, fails or is reset.
///
/// Every await that can block on the peer (the next command, `write_all`, the
/// FIN ack) is raced against the out-of-band abort, so a reset takes effect
/// even with a full command queue behind a write stalled on flow control. On
/// abort the QUIC stream is reset with the caller's code, the queue is closed
/// and drained (dropping each queued chunk releases its byte reservation,
/// dropping a FIN ack sender fails its waiter), and parked writers see the
/// closed queue as `E_STREAM_RESET`.
pub(super) async fn run_write_bridge(
    mut send_stream: wtransport::SendStream,
    mut write_rx: mpsc::Receiver<StreamCmd>,
    state: WriteErrorSlot,
) {
    let outcome: std::result::Result<(), u32> = async {
        loop {
            let Some(cmd) = abortable(&state.abort, write_rx.recv()).await? else {
                return Ok(());
            };
            match cmd {
                StreamCmd::Data(chunk) => {
                    // The chunk holds its byte reservation until it drops at the
                    // end of this arm, after the write completes, fails or aborts.
                    match abortable(&state.abort, send_stream.write_all(chunk.as_bytes())).await? {
                        Ok(()) => {}
                        Err(e) => {
                            state.record_fault(StreamFault::from_write(&e));
                            return Ok(());
                        }
                    }
                }
                StreamCmd::Finish => {
                    if let Err(fault) =
                        abortable(&state.abort, finish_send_stream(&mut send_stream)).await?
                    {
                        state.record_fault(fault);
                    }
                    return Ok(());
                }
                StreamCmd::FinishWithAck(done_tx) => {
                    let ret = abortable(&state.abort, finish_send_stream(&mut send_stream)).await?;
                    if let Err(fault) = ret {
                        state.record_fault(fault);
                    }
                    let _ = done_tx.send(ret);
                    return Ok(());
                }
            }
        }
    }
    .await;
    if let Err(code) = outcome {
        let _ = send_stream.reset(code);
    }
    write_rx.close();
    while write_rx.try_recv().is_ok() {}
}

pub(super) fn spawn_bidi_write_bridge_on(
    rt: &tokio::runtime::Runtime,
    send_stream: wtransport::SendStream,
    write_rx: mpsc::Receiver<StreamCmd>,
    state: WriteErrorSlot,
) {
    rt.spawn(run_write_bridge(send_stream, write_rx, state));
}

pub(crate) fn spawn_uni_send_bridge(
    send_stream: wtransport::SendStream,
    guard: Option<StreamGuard>,
    budget: Option<StreamBudget>,
) -> (mpsc::Sender<StreamCmd>, Option<WriteErrorSlot>) {
    spawn_uni_send_bridge_on(&RUNTIME, send_stream, guard, budget)
}

pub(crate) fn spawn_uni_send_bridge_on(
    rt: &tokio::runtime::Runtime,
    send_stream: wtransport::SendStream,
    guard: Option<StreamGuard>,
    budget: Option<StreamBudget>,
) -> (mpsc::Sender<StreamCmd>, Option<WriteErrorSlot>) {
    let (write_tx, write_rx) = mpsc::channel::<StreamCmd>(STREAM_CHANNEL_CAPACITY);
    let state = WriteState::new();
    let bridge_state = Arc::clone(&state);
    rt.spawn(async move {
        let _guard = guard;
        // Each StreamCmd::Data carries its own reservation via StreamChunk.
        drop(budget);
        run_write_bridge(send_stream, write_rx, bridge_state).await;
    });

    (write_tx, Some(state))
}
