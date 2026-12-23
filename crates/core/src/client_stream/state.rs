//! Stream write state, out-of-band abort latch, admission deadlines, and commands.

use super::*;
use crate::error::from_reason as wt_from_reason;
use crate::error::{WtError, WtResult};
use crate::stream_fault::StreamFault;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use tokio::sync::{Notify, mpsc, oneshot};

pub(super) struct SendAbort {
    pub(super) code: AtomicU64,
    pub(super) notify: Notify,
}

impl SendAbort {
    const UNSET: u64 = u64::MAX;

    pub(super) fn new() -> Self {
        Self {
            code: AtomicU64::new(Self::UNSET),
            notify: Notify::new(),
        }
    }

    /// First reset wins; later ones are ignored.
    pub(super) fn fire(&self, code: u32) {
        let _ = self.code.compare_exchange(
            Self::UNSET,
            u64::from(code),
            Ordering::AcqRel,
            Ordering::Acquire,
        );
        self.notify.notify_one();
    }

    pub(super) fn code(&self) -> Option<u32> {
        match self.code.load(Ordering::Acquire) {
            Self::UNSET => None,
            code => Some(code as u32),
        }
    }

    /// Resolves once a reset has been fired (immediately if one already was).
    pub(super) async fn fired(&self) -> u32 {
        loop {
            if let Some(code) = self.code() {
                return code;
            }
            self.notify.notified().await;
        }
    }
}

/// Run `fut` unless a reset fires first; `Err(code)` means the reset won and
/// `fut` was dropped mid-flight.
pub(super) async fn abortable<F: std::future::Future>(
    abort: &SendAbort,
    fut: F,
) -> std::result::Result<F::Output, u32> {
    tokio::select! {
        biased;
        code = abort.fired() => Err(code),
        out = fut => Ok(out),
    }
}

/// Failure slot plus abort signal for one stream's write half.
pub struct WriteState {
    runtime: BridgeRuntime,
    #[cfg(test)]
    pub(super) fixture_runtime: Option<tokio::runtime::Handle>,
    /// Reset, dispose, or a peer fault cancels enqueues already waiting on
    /// the bridge. A graceful FIN waits for those writes.
    enqueue_cancelled: AtomicBool,
    pub(super) fault: Mutex<Option<StreamFault>>,
    pub(super) abort: SendAbort,
    /// Woken, for every waiter, when the half ends: a recorded fault, a reset,
    /// a finish or a dispose. A write waiting for send room settles on it at
    /// once. The abort latch stays the bridge's alone: it wakes one waiter.
    pub(super) ended: Notify,
    /// One write at a time.
    pub(super) gate: super::write_gate::WriteGate,
}

impl WriteState {
    pub(super) fn new(runtime: BridgeRuntime) -> Arc<Self> {
        Arc::new(Self {
            runtime,
            #[cfg(test)]
            fixture_runtime: None,
            enqueue_cancelled: AtomicBool::new(false),
            fault: Mutex::new(None),
            abort: SendAbort::new(),
            ended: Notify::new(),
            gate: Default::default(),
        })
    }

    pub(super) fn runtime(&self) -> &BridgeRuntime {
        &self.runtime
    }

    /// Reset the half out of band with `code` (the first reset wins) and wake
    /// every write waiting on it.
    pub(super) fn abort(&self, code: u32) {
        self.abort.fire(code);
        self.cancel_enqueues();
    }

    pub(super) fn fault(&self) -> Option<StreamFault> {
        self.fault.lock().ok().and_then(|guard| *guard)
    }

    /// The first failure sticks.
    pub(super) fn record_fault(&self, fault: StreamFault) {
        if let Ok(mut guard) = self.fault.lock()
            && guard.is_none()
        {
            *guard = Some(fault);
        }
        self.cancel_enqueues();
    }

    pub(super) fn cancel_enqueues(&self) {
        self.enqueue_cancelled.store(true, Ordering::Release);
        self.ended.notify_waiters();
    }

    pub(super) async fn enqueues_cancelled(&self) {
        loop {
            let ended = self.ended.notified();
            if self.enqueue_cancelled.load(Ordering::Acquire) {
                return;
            }
            ended.await;
        }
    }

    pub(super) fn send_finish(&self, tx: &mpsc::Sender<StreamCmd>) {
        if let Err(mpsc::error::TrySendError::Full(cmd)) = tx.try_send(StreamCmd::Finish) {
            let tx = tx.clone();
            #[cfg(test)]
            let runtime = self
                .fixture_runtime
                .as_ref()
                .unwrap_or_else(|| self.runtime.get());
            #[cfg(not(test))]
            let runtime = self.runtime.get();
            runtime.spawn(async move {
                let _ = tx.send(cmd).await;
            });
        }
    }
}

/// Time left before `deadline`, or `None` when the stream has no budget (and so
/// no configured backpressure timeout).
pub(super) fn remaining_until(
    deadline: Option<tokio::time::Instant>,
) -> Option<tokio::time::Duration> {
    deadline.map(|d| d.saturating_duration_since(tokio::time::Instant::now()))
}

/// Enqueue a command for the write bridge within the backpressure deadline.
/// A command that cannot be enqueued in time is dropped (a data chunk releases
/// its byte reservation) and reported as `E_BACKPRESSURE_TIMEOUT`. A closed
/// queue means the bridge is gone: the failure it recorded in `state` before
/// closing (a peer STOP_SENDING, a failed write) is what ended the half, and a
/// bridge that recorded none was reset locally.
pub(super) async fn enqueue_before(
    tx: &mpsc::Sender<StreamCmd>,
    cmd: StreamCmd,
    deadline: Option<tokio::time::Instant>,
    state: Option<&WriteState>,
    budget: Option<&StreamBudget>,
) -> WtResult<()> {
    let sent = match remaining_until(deadline) {
        None => tx.send(cmd).await,
        Some(left) => match tokio::time::timeout(left, tx.send(cmd)).await {
            Ok(sent) => sent,
            Err(_) => {
                if let Some(b) = budget {
                    b.note_backpressure_timeout();
                }
                return Err(wt_from_reason("E_BACKPRESSURE_TIMEOUT"));
            }
        },
    };
    sent.map_err(|_| ended_half_error(state))
}

/// Why a write on a send half that is already over fails: the recorded fault,
/// so a half the session's end cut off reports E_SESSION_CLOSED even when a
/// teardown reset or finish lands after it, else E_STREAM_RESET for a local
/// reset or finish.
pub(super) fn ended_half_error(state: Option<&WriteState>) -> WtError {
    state
        .and_then(WriteState::fault)
        .unwrap_or(StreamFault::Code("E_STREAM_RESET"))
        .into_error()
}

pub(super) fn session_closed_error() -> WtError {
    StreamFault::Code(crate::stream_fault::E_SESSION_CLOSED).into_error()
}

/// The point by which one admission step (reservation or enqueue) must finish.
pub(super) fn admission_deadline(budget: Option<&StreamBudget>) -> Option<tokio::time::Instant> {
    budget.map(|b| {
        tokio::time::Instant::now() + tokio::time::Duration::from_millis(b.backpressure_timeout_ms)
    })
}

/// Commands sent from JS to the write bridge task. A reset is not one of them:
/// it is signalled through [`SendAbort`] so it cannot queue behind stalled data.
pub(crate) enum StreamCmd {
    /// Outbound stream data carrying its own byte-budget reservation, so a
    /// buffered write released on teardown cannot leak the budget.
    Data(super::send_budget::SendChunk),
    Finish,
    FinishWithAck(oneshot::Sender<std::result::Result<(), StreamFault>>),
}

pub(super) type WriteErrorSlot = Arc<WriteState>;
/// A bidi send half's share of the stream slot, reachable from both the
/// handle and the write bridge so whichever is done first gives it back.
pub(super) type SendSlot = Arc<Mutex<Option<StreamGuard>>>;

/// A bidi send half nobody has written yet, shared with its idle watcher.
pub(super) type LazySend = Arc<Mutex<Option<wtransport::SendStream>>>;

pub(super) fn release_send_slot(slot: &SendSlot) {
    let share = match slot.lock() {
        Ok(mut guard) => guard.take(),
        Err(poisoned) => poisoned.into_inner().take(),
    };
    drop(share);
}
/// Shared slot for the read half's failure (E_STREAM_RESET, E_SESSION_CLOSED).
pub(super) type ReadErrorSlot = Arc<Mutex<Option<StreamFault>>>;
pub(super) type ReadBridgeParts = (
    mpsc::Receiver<StreamChunk>,
    oneshot::Sender<u32>,
    ReadErrorSlot,
);
