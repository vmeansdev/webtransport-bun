//! Zero-copy discard drains, await probe, and deferred bridge permits.

use super::*;
use crate::error::from_reason as wt_from_reason;
use crate::stream_fault::{DiscardFault, StreamFault};
use napi::Result;
use once_cell::sync::Lazy;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use tokio::sync::{Mutex as TokioMutex, Notify, OwnedSemaphorePermit, Semaphore, mpsc, oneshot};

pub(super) const BUDGET_POLL_INTERVAL: tokio::time::Duration =
    tokio::time::Duration::from_millis(50);
// Read streams in bounded chunks. A per-bridge scratch buffer is retained for
// the lifetime of each accepted stream, so keep it below the app-level queue
// budget while preserving arbitrary payload delivery through repeated reads.
pub(crate) const STREAM_READ_BUFFER_BYTES: usize = 4 * 1024;

/// Consume a QUIC receive stream without allocating a bridge or copying the
/// payload into a JS-visible buffer. The caller owns the stream accounting
/// guard and decides how to report the result.
pub(crate) async fn discard_recv_stream(
    mut recv_stream: wtransport::RecvStream,
    scratch: &mut [u8],
) -> std::result::Result<(), DiscardFault> {
    loop {
        match super::bridges_read::read_wire(&mut recv_stream, scratch).await {
            Ok(Some(_)) => {}
            Ok(None) => return Ok(()),
            Err(error) => return Err(StreamFault::from_read(&error).into()),
        }
    }
}

/// Consume a native black-hole stream to EOF without copying payload bytes
/// into an application buffer. Quinn's chunk API hands out the received bytes
/// for the duration of the loop iteration; dropping each chunk immediately
/// preserves full delivery/error accounting while avoiding a temporary copy.
pub(crate) async fn discard_recv_stream_zero_copy(
    mut recv_stream: wtransport::RecvStream,
) -> std::result::Result<(), DiscardFault> {
    loop {
        match recv_stream
            .quic_stream_mut()
            .read_chunk(STREAM_READ_BUFFER_BYTES, true)
            .await
        {
            Ok(Some(_)) => {}
            Ok(None) => return Ok(()),
            Err(error) => {
                return Err(StreamFault::from_quic_read(&error).into());
            }
        }
    }
}

pub(super) const STREAM_CHANNEL_CAPACITY: usize = 256;

// Accepted server streams are exposed lazily, but a probe or application can
// still call `read()` on many of them at once. Keep the native receive bridge
// fan-out bounded so that each concurrent stream cannot create an unbounded
// burst of Tokio tasks, channels, and scratch buffers. Streams beyond this
// limit remain in their deferred state and naturally apply QUIC backpressure
// until an earlier bridge completes or is disposed.
pub(super) const DEFERRED_READ_BRIDGE_CAPACITY: usize = 64;
pub(super) static DEFERRED_READ_BRIDGES: Lazy<Arc<Semaphore>> =
    Lazy::new(|| Arc::new(Semaphore::new(DEFERRED_READ_BRIDGE_CAPACITY)));

// These counters intentionally track the NAPI stream-handle objects, not the
// Tokio bridge tasks.  The server drain metrics already prove that bridge
// owners and their task guards have gone away; these counters tell us whether
// the JS-visible native handles are still retained after the facade closes.

/// End a send half nobody wrote, finished or reset, as its handle lets go of
/// it. A stream the application never received (it sat in the accept queue,
/// or its create call lost its caller, when the session ended) is reset with
/// `WT_SESSION_GONE` (§6), which the peer reads as the session ending (see
/// `StreamFault::from_quic_read`); one the application held and let go of is
/// finished, as a written half's bridge does and as quinn's drop did in
/// 0.3.0. Once the connection has closed neither reaches the wire.
pub(super) fn end_unfinished_lazy_send(
    lazy_send_stream: &Mutex<Option<wtransport::SendStream>>,
    delivered: bool,
) {
    let Ok(mut lazy) = lazy_send_stream.lock() else {
        return;
    };
    let Some(mut send) = lazy.take() else {
        return;
    };
    let send = send.quic_stream_mut();
    if delivered {
        let _ = send.finish();
    } else {
        let _ = send.reset(crate::stream_fault::WT_SESSION_GONE.into());
    }
}

pub(super) fn should_reset_on_oversized_chunk(sz: u64, budget: Option<&StreamBudget>) -> bool {
    budget.is_some_and(|b| sz > b.max_stream)
}

/// Budget in force for a deferred stream, materializing the retained config on
/// first use. Whichever half of the stream is touched first — a read or a write
/// — installs the budget; the send half derives its own counter from it with
/// [`StreamBudget::for_send`].
pub(super) fn installed_budget(budget: &Mutex<BudgetSlot>) -> Result<Option<StreamBudget>> {
    let mut slot = budget
        .lock()
        .map_err(|_| napi::Error::from_reason("E_INTERNAL: stream budget lock poisoned"))?;
    if matches!(*slot, BudgetSlot::Deferred(_))
        && let BudgetSlot::Deferred(config) = std::mem::replace(&mut *slot, BudgetSlot::None)
    {
        *slot = BudgetSlot::Installed(config.materialize());
    }
    Ok(slot.installed().cloned())
}

/// Await-point accounting for leak forensics: each counter tracks how many
/// futures are CURRENTLY inside a given await. A counter that still holds
/// thousands after teardown names the stuck await pinning napi handles.
/// Guards decrement on drop, so cancelled futures are accounted correctly.
pub(crate) mod await_probe {
    use std::sync::atomic::{AtomicI64, Ordering};

    pub(crate) static READ_METHOD: AtomicI64 = AtomicI64::new(0);
    pub(crate) static WRITE_METHOD: AtomicI64 = AtomicI64::new(0);
    pub(crate) static FINISH_METHOD: AtomicI64 = AtomicI64::new(0);
    pub(crate) static PERMIT_WAIT: AtomicI64 = AtomicI64::new(0);
    pub(crate) static RX_MUTEX: AtomicI64 = AtomicI64::new(0);
    pub(crate) static RX_RECV: AtomicI64 = AtomicI64::new(0);
    pub(crate) static DIRECT_QUINN_READ: AtomicI64 = AtomicI64::new(0);
    pub(crate) static DIRECT_BUDGET_WAIT: AtomicI64 = AtomicI64::new(0);
    pub(crate) static BRIDGE_SELECT: AtomicI64 = AtomicI64::new(0);
    pub(crate) static BRIDGE_BUDGET_WAIT: AtomicI64 = AtomicI64::new(0);
    pub(crate) static BRIDGE_SEND: AtomicI64 = AtomicI64::new(0);

    pub(crate) struct Guard(&'static AtomicI64);
    impl Drop for Guard {
        fn drop(&mut self) {
            self.0.fetch_sub(1, Ordering::Relaxed);
        }
    }
    pub(crate) fn enter(counter: &'static AtomicI64) -> Guard {
        counter.fetch_add(1, Ordering::Relaxed);
        Guard(counter)
    }
    pub(crate) fn snapshot() -> Vec<(&'static str, i64)> {
        [
            ("readMethod", &READ_METHOD),
            ("writeMethod", &WRITE_METHOD),
            ("finishMethod", &FINISH_METHOD),
            ("permitWait", &PERMIT_WAIT),
            ("rxMutex", &RX_MUTEX),
            ("rxRecv", &RX_RECV),
            ("directQuinnRead", &DIRECT_QUINN_READ),
            ("directBudgetWait", &DIRECT_BUDGET_WAIT),
            ("bridgeSelect", &BRIDGE_SELECT),
            ("bridgeBudgetWait", &BRIDGE_BUDGET_WAIT),
            ("bridgeSend", &BRIDGE_SEND),
        ]
        .iter()
        .map(|(name, counter)| (*name, counter.load(Ordering::Relaxed)))
        .collect()
    }
}

pub(super) async fn acquire_deferred_read_bridge_permit(
    read_abort: &Notify,
    read_aborted: &AtomicBool,
) -> Result<OwnedSemaphorePermit> {
    // Armed before the flag is read; see `read_deferred_direct_batch`.
    let notified = read_abort.notified();
    tokio::pin!(notified);
    if read_aborted.load(Ordering::Acquire) {
        return Err(wt_from_reason("E_STREAM_RESET"));
    }
    let _probe = await_probe::enter(&await_probe::PERMIT_WAIT);
    tokio::select! {
        permit = DEFERRED_READ_BRIDGES.clone().acquire_owned() => permit
            .map_err(|_| wt_from_reason("E_SESSION_CLOSED")),
        _ = &mut notified => Err(wt_from_reason("E_STREAM_RESET")),
    }
}

/// The handle slots a started receive bridge is installed into.
pub(super) struct ReadBridgeSlots<'a> {
    pub(super) read_rx: &'a Mutex<Option<Arc<TokioMutex<mpsc::Receiver<StreamChunk>>>>>,
    pub(super) stop_tx: &'a Mutex<Option<oneshot::Sender<u32>>>,
    pub(super) error_slot: &'a Mutex<Option<ReadErrorSlot>>,
    pub(super) read_aborted: &'a AtomicBool,
    pub(super) stop_code: &'a AtomicU32,
}

/// Install a started receive bridge on its handle.
///
/// The stopper (`stop_sending` or dispose) sets the abort flag and then takes
/// `stop_tx`; a bridge whose `stop_tx` went in after that take would run
/// unstopped with the stream in hand, so the flag is re-read once `stop_tx`
/// is in. A bridge started after an abort is stopped here and its queue is
/// taken back off the handle, so the chunks it already queued give their
/// reservations back now instead of at dispose; the read that started it,
/// and every later one, rejects with `E_STREAM_RESET`.
pub(super) fn install_read_bridge(
    slots: ReadBridgeSlots<'_>,
    (read_rx, stop_tx, error_slot): ReadBridgeParts,
) -> Result<()> {
    slots
        .read_rx
        .lock()
        .map_err(|_| napi::Error::from_reason("E_INTERNAL: stream read lock poisoned"))?
        .replace(Arc::new(TokioMutex::new(read_rx)));
    slots
        .stop_tx
        .lock()
        .map_err(|_| napi::Error::from_reason("E_INTERNAL: stream stop lock poisoned"))?
        .replace(stop_tx);
    slots
        .error_slot
        .lock()
        .map_err(|_| napi::Error::from_reason("E_INTERNAL: deferred error lock poisoned"))?
        .replace(error_slot);
    if !slots.read_aborted.load(Ordering::Acquire) {
        return Ok(());
    }
    if let Ok(mut guard) = slots.stop_tx.lock()
        && let Some(tx) = guard.take()
    {
        let _ = tx.send(slots.stop_code.load(Ordering::Acquire));
    }
    // Release must happen even past a poisoned lock: `take` is one step.
    slots
        .read_rx
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .take();
    Err(wt_from_reason("E_STREAM_RESET"))
}

/// Stop the receive half of a stream the application never received (it sat
/// in the accept queue, or its accept call lost its caller, when the session
/// ended) with `WT_SESSION_GONE`, as draft-ietf-webtrans-http3 §6 asks. Left
/// to quinn, dropping the unread half would stop it with a raw 0 the peer
/// cannot tell from an application's code.
pub(super) fn stop_undelivered_receive(
    deferred_recv: &Mutex<Option<(wtransport::RecvStream, StreamGuard)>>,
    delivered: bool,
) {
    if delivered {
        return;
    }
    let Ok(mut deferred) = deferred_recv.lock() else {
        return;
    };
    if let Some((mut recv, _guard)) = deferred.take() {
        let _ = recv
            .quic_stream_mut()
            .stop(crate::stream_fault::WT_SESSION_GONE.into());
    }
}

pub(super) fn mark_abandoned_receive(
    deferred_recv: &Mutex<Option<(wtransport::RecvStream, StreamGuard)>>,
    slot_watch: &std::sync::OnceLock<Arc<AtomicBool>>,
    handled: bool,
) {
    if handled {
        return;
    }
    if let Ok(mut deferred) = deferred_recv.lock()
        && let Some((_, guard)) = deferred.as_mut()
    {
        guard.mark_abandoned();
        return;
    }
    if let Some(watch) = slot_watch.get() {
        watch.store(true, Ordering::Release);
    }
}
