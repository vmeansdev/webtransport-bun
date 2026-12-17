//! Background write-bridge tasks for bidi and uni send streams.

use super::send_budget::{SendChunk, SEND_STEP_BYTES};
use super::*;
use crate::panic_guard::panic_point;
use crate::stream_fault::StreamFault;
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

/// The RESET_STREAM code answering a peer's STOP_SENDING: the peer's code as
/// it came on the wire. An application code is already in the WebTransport
/// range; `WT_SESSION_GONE` is a bare QUIC code and must not be mapped into
/// that range as if an application had chosen it.
pub(super) fn stop_answer_code(raw: wtransport::quinn::VarInt) -> wtransport::quinn::VarInt {
    raw
}

/// What ended a write bridge's wait for its next command.
enum Idle {
    Command(Option<StreamCmd>),
    Stopped(
        std::result::Result<Option<wtransport::quinn::VarInt>, wtransport::quinn::StoppedError>,
    ),
}

async fn wait_for_command(
    abort: &super::state::SendAbort,
    next: impl std::future::Future<Output = Idle>,
) -> std::result::Result<Idle, u32> {
    let idle = abortable(abort, next).await?;
    // Reset can fire after select polls the latch but before recv observes
    // disposal of the last sender. Never turn that reset into an implicit FIN.
    if matches!(idle, Idle::Command(None)) {
        if let Some(code) = abort.code() {
            return Err(code);
        }
    }
    Ok(idle)
}

/// What one write bridge owns. A bridge that ends by panicking would otherwise
/// look like a clean end: quinn finishes a dropped stream, so the peer would
/// take truncated data for all of it.
struct WriteBridge {
    send_stream: wtransport::SendStream,
    write_rx: mpsc::Receiver<StreamCmd>,
    state: WriteErrorSlot,
    /// The command being carried out.
    current: Option<StreamCmd>,
    ended: bool,
}

impl Drop for WriteBridge {
    /// The fault is recorded and the queue closed before the current command
    /// gives its bytes back, so a writer those bytes wake reports the fault.
    fn drop(&mut self) {
        if self.ended {
            return;
        }
        let fault = StreamFault::Code("E_INTERNAL");
        self.state.record_fault(fault);
        self.write_rx.close();
        let _ = self.send_stream.reset(0);
        if let Some(StreamCmd::FinishWithAck(done_tx)) = self.current.take() {
            let _ = done_tx.send(Err(fault));
        }
        crate::runtime_events::report_stderr!(
            "webtransport-native: stream write task panicked (contained)"
        );
    }
}

/// Gives a bidi send half's slot share back however its bridge ends.
struct SendSlotShare(SendSlot);

impl Drop for SendSlotShare {
    fn drop(&mut self) {
        release_send_slot(&self.0);
    }
}

/// Drive one stream's write half until it finishes, fails or is reset.
///
/// A half whose command queue closes with no finish in it was let go of
/// unfinished (collected or disposed): it is finished once every queued chunk
/// is written, so the peer reads every byte of a resolved write, as when
/// quinn finishes a dropped stream. After the connection closed that finish
/// puts nothing on the wire.
///
/// Every await that can block on the peer (the next command, a chunk's write,
/// the FIN ack) is raced against the out-of-band abort, so a reset takes effect
/// even with a full command queue behind a write stalled on flow control. On
/// abort the QUIC stream is reset with the caller's code, the queue is closed
/// and drained (dropping each queued chunk releases its byte reservation,
/// dropping a FIN ack sender fails its waiter), and parked writers see the
/// closed queue as `E_STREAM_RESET`.
///
/// While it waits for a command it also watches for the peer's STOP_SENDING:
/// the half is then over (the next write fails with the peer's code), so it
/// answers with RESET_STREAM carrying that code and exits, which gives back
/// the slot share the bridge holds without waiting for another write.
pub(super) async fn run_write_bridge(
    send_stream: wtransport::SendStream,
    write_rx: mpsc::Receiver<StreamCmd>,
    state: WriteErrorSlot,
) {
    let mut bridge = WriteBridge {
        send_stream,
        write_rx,
        state,
        current: None,
        ended: false,
    };
    let WriteBridge {
        send_stream,
        write_rx,
        state,
        current,
        ended,
    } = &mut bridge;
    let stopped = send_stream.quic_stream().stopped();
    tokio::pin!(stopped);
    let mut watch_stop = true;
    // Only the connection closing ends the session from here. A peer's
    // WT_SESSION_GONE stop on this one stream fails the stream with
    // E_SESSION_CLOSED but leaves the session to its close.
    let mut connection_lost = false;
    let outcome: std::result::Result<(), u32> = async {
        loop {
            let idle = wait_for_command(&state.abort, async {
                if !watch_stop {
                    return Idle::Command(write_rx.recv().await);
                }
                tokio::select! {
                    biased;
                    cmd = write_rx.recv() => Idle::Command(cmd),
                    stop = &mut stopped => Idle::Stopped(stop),
                }
            })
            .await?;
            let cmd = match idle {
                Idle::Command(Some(cmd)) => cmd,
                // Every sender is gone and no finish was queued ahead of
                // that: the handle was collected or disposed unfinished, and
                // every chunk queued before it has been written. A reset
                // would make the peer discard bytes it has not read yet.
                Idle::Command(None) => {
                    let _ = send_stream.quic_stream_mut().finish();
                    return Ok(());
                }
                Idle::Stopped(Ok(Some(raw))) => {
                    state.record_fault(StreamFault::peer_stopped(raw.into_inner()));
                    let _ = send_stream.quic_stream_mut().reset(stop_answer_code(raw));
                    return Ok(());
                }
                // The connection closed under an idle half: its session ended.
                // Recorded now, or a write parked on the session's budget
                // would later find the queue closed with no cause, or have
                // its bytes taken after the end.
                Idle::Stopped(Err(wtransport::quinn::StoppedError::ConnectionLost(_))) => {
                    connection_lost = true;
                    state.record_fault(StreamFault::Code(crate::stream_fault::E_SESSION_CLOSED));
                    return Ok(());
                }
                // Nothing to stop: only commands can end the bridge now.
                Idle::Stopped(_) => {
                    watch_stop = false;
                    continue;
                }
            };
            let cmd = current.insert(cmd);
            panic_point(panic_owner(&**state), "write command");
            match cmd {
                StreamCmd::Data(chunk) => {
                    let written =
                        abortable(&state.abort, write_releasing(send_stream, chunk, state)).await;
                    // On failure close the queue while the chunk still holds
                    // what the transport has not taken: releasing it wakes
                    // writers parked on the budget, and an open queue would
                    // take (and resolve) their data only for the drain below to
                    // drop it unsent. The fault is recorded first, so a woken
                    // writer reports it.
                    match written {
                        Ok(Ok(())) => *current = None,
                        Ok(Err(e)) => {
                            if matches!(e, wtransport::error::StreamWriteError::NotConnected) {
                                connection_lost = true;
                                chunk.end_session();
                            }
                            state.record_fault(StreamFault::from_write(&e));
                            write_rx.close();
                            return Ok(());
                        }
                        Err(code) => {
                            write_rx.close();
                            return Err(code);
                        }
                    }
                }
                StreamCmd::Finish => {
                    if let Err(fault) =
                        abortable(&state.abort, finish_send_stream(send_stream)).await?
                    {
                        state.record_fault(fault);
                    }
                    return Ok(());
                }
                StreamCmd::FinishWithAck(_) => {
                    let ret = abortable(&state.abort, finish_send_stream(send_stream)).await?;
                    if let Err(fault) = ret {
                        state.record_fault(fault);
                    }
                    if let Some(StreamCmd::FinishWithAck(done_tx)) = current.take() {
                        let _ = done_tx.send(ret);
                    }
                    return Ok(());
                }
            }
        }
    }
    .await;
    *current = None;
    if let Err(code) = outcome {
        let _ = send_stream.reset(code);
    }
    write_rx.close();
    // A chunk that went in after the connection closed marks the session's end
    // before its bytes free up, as a failed write does above.
    while let Ok(cmd) = write_rx.try_recv() {
        if let (true, StreamCmd::Data(chunk)) = (connection_lost, &cmd) {
            chunk.end_session();
        }
    }
    *ended = true;
}

/// What a test names to arm a [`panic_point`] in one stream's bridge.
pub(super) fn panic_owner<T>(shared: &T) -> u64 {
    std::ptr::from_ref(shared).addr() as u64
}

/// Write the whole chunk, giving its bytes back as the transport accepts
/// them, [`SEND_STEP_BYTES`] or more at a time and the rest at the end, so a
/// stream that holds a cap-sized chunk regains room while it drains. A chunk
/// the transport takes in one call costs one release, as a single
/// `write_all` did.
async fn write_releasing(
    send_stream: &mut wtransport::SendStream,
    chunk: &mut SendChunk,
    state: &WriteState,
) -> std::result::Result<(), wtransport::error::StreamWriteError> {
    let len = chunk.as_bytes().len();
    let mut offset = 0;
    let mut accepted = 0;
    while offset < len {
        let n = send_stream.write(&chunk.as_bytes()[offset..]).await?;
        offset += n;
        accepted += n;
        if accepted >= SEND_STEP_BYTES || offset == len {
            chunk.release_part(accepted);
            accepted = 0;
        }
        panic_point(panic_owner(state), "mid-write");
    }
    Ok(())
}

pub(super) fn spawn_bidi_write_bridge_on(
    rt: &tokio::runtime::Runtime,
    send_stream: wtransport::SendStream,
    slot: SendSlot,
    write_rx: mpsc::Receiver<StreamCmd>,
    state: WriteErrorSlot,
) {
    rt.spawn(async move {
        let _share = SendSlotShare(slot);
        run_write_bridge(send_stream, write_rx, state).await;
    });
}

pub(crate) fn spawn_uni_send_bridge(
    send_stream: wtransport::SendStream,
    guard: Option<StreamGuard>,
    budget: Option<StreamBudget>,
) -> (mpsc::Sender<StreamCmd>, Option<WriteErrorSlot>) {
    spawn_uni_send_bridge_on(BridgeRuntime::Server, send_stream, guard, budget)
}

pub(crate) fn spawn_uni_send_bridge_on(
    runtime: BridgeRuntime,
    send_stream: wtransport::SendStream,
    guard: Option<StreamGuard>,
    budget: Option<StreamBudget>,
) -> (mpsc::Sender<StreamCmd>, Option<WriteErrorSlot>) {
    let (write_tx, write_rx) = mpsc::channel::<StreamCmd>(STREAM_CHANNEL_CAPACITY);
    let state = WriteState::new(runtime);
    let bridge_state = Arc::clone(&state);
    runtime.get().spawn(async move {
        let _guard = guard;
        // Each StreamCmd::Data carries its own reservation via SendChunk.
        drop(budget);
        run_write_bridge(send_stream, write_rx, bridge_state).await;
    });

    (write_tx, Some(state))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn reset_during_queue_close_wins_over_implicit_finish() {
        let abort = SendAbort::new();
        let (tx, mut rx) = mpsc::channel(1);
        let result = wait_for_command(&abort, async {
            // The abort branch has already polled pending in this select.
            abort.fire(42);
            abort.fire(7);
            drop(tx);
            Idle::Command(rx.recv().await)
        })
        .await;
        assert!(matches!(result, Err(42)));
    }

    #[tokio::test]
    async fn unreset_queue_close_still_requests_implicit_finish() {
        let abort = SendAbort::new();
        let result = wait_for_command(&abort, async { Idle::Command(None) }).await;
        assert!(matches!(result, Ok(Idle::Command(None))));
    }
}
