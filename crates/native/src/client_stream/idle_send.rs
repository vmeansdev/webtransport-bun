//! A bidi send half nobody has written: its write state and the watcher that
//! ends it on the peer's STOP_SENDING without a write bridge.

use super::*;
use crate::stream_fault::{StreamFault, peer_app_code, wire_code};
use napi::Result;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use tokio::sync::oneshot;

impl ClientBidiStreamHandle {
    pub(super) fn write_state_or_init(&self) -> Result<WriteErrorSlot> {
        let mut slot = self
            .write_error_slot
            .lock()
            .map_err(|_| napi::Error::from_reason("E_INTERNAL: write error lock poisoned"))?;
        Ok(slot
            .get_or_insert_with(|| WriteState::new(self.bridge_runtime))
            .clone())
    }

    pub(super) fn end_idle_send_watch(&self) {
        if let Ok(mut watch) = self.idle_send_watch.lock() {
            watch.take();
        }
    }

    /// Called once the receive half has ended or left JavaScript's hands (a
    /// read saw the peer's FIN or reset, a local stop, a sink took it). A send
    /// half nobody has written still holds a slot share, and nothing else
    /// would notice the peer's STOP_SENDING for it, so the slot would stay
    /// held until the session ends or the handle is collected. Watch for that
    /// STOP_SENDING without materialising a write bridge (no command queue
    /// until the first write); see [`watch_lazy_send_stop`]. Started at most
    /// once, and ended by a write, a reset or `dispose`.
    pub(super) fn watch_idle_send_half(&self) {
        if self.finished.load(Ordering::Acquire) {
            return;
        }
        let Ok(lazy) = self.lazy_send_stream.lock() else {
            return;
        };
        let Some(send_stream) = lazy.as_ref() else {
            return;
        };
        let Ok(mut watch) = self.idle_send_watch.lock() else {
            return;
        };
        if watch.is_some() {
            return;
        }
        let Ok(state) = self.write_state_or_init() else {
            return;
        };
        let (cancel_tx, cancel_rx) = oneshot::channel();
        *watch = Some(cancel_tx);
        self.bridge_runtime.get().spawn(watch_lazy_send_stop(
            send_stream.quic_stream().stopped(),
            cancel_rx,
            Arc::clone(&self.lazy_send_stream),
            Arc::clone(&self.send_slot),
            state,
        ));
    }
}

/// Whether a read result means the receive half is over for JavaScript: its
/// end or a stream error, not data. A session that ended takes the send half
/// with it, so there is nothing to watch for then.
pub(super) fn read_ended_receive_half<T>(result: &Result<Option<T>>) -> bool {
    match result {
        Ok(Some(_)) => false,
        Ok(None) => true,
        Err(error) => !error
            .reason
            .starts_with(crate::stream_fault::E_SESSION_CLOSED),
    }
}

/// Waits for the peer's STOP_SENDING on a send half nobody has written. On
/// it, the half ends as the write bridge would end it: the fault is recorded
/// for the next write, RESET_STREAM goes out with the peer's code and the
/// slot share comes back. Ends without acting when cancelled, when a write
/// took the stream first, or when the stream or the connection is gone.
pub(super) async fn watch_lazy_send_stop(
    stopped: impl std::future::Future<
        Output = std::result::Result<
            Option<wtransport::quinn::VarInt>,
            wtransport::quinn::StoppedError,
        >,
    >,
    cancel: oneshot::Receiver<()>,
    lazy: LazySend,
    slot: SendSlot,
    state: WriteErrorSlot,
) {
    let raw = tokio::select! {
        stop = stopped => match stop {
            Ok(Some(raw)) => raw,
            _ => return,
        },
        _ = cancel => return,
    };
    let wire = wire_code(raw);
    let code = peer_app_code(wire);
    let taken = match lazy.lock() {
        Ok(mut lazy) => {
            let taken = lazy.take();
            if taken.is_some() {
                state.record_fault(StreamFault::peer_stopped(wire));
            }
            taken
        }
        Err(_) => None,
    };
    if let Some(mut send_stream) = taken {
        let _ = send_stream.reset(code);
        release_send_slot(&slot);
    }
}
