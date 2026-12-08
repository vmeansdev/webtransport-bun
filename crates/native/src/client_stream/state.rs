//! Stream write state, out-of-band abort latch, admission deadlines, and commands.

use super::*;
use crate::error::from_reason as wt_from_reason;
use crate::stream_fault::StreamFault;
use napi::Result;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use tokio::sync::{mpsc, oneshot, Mutex as TokioMutex, Notify};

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
    pub(super) fault: Mutex<Option<StreamFault>>,
    pub(super) abort: SendAbort,
}

impl WriteState {
    pub(super) fn new() -> Arc<Self> {
        Arc::new(Self {
            fault: Mutex::new(None),
            abort: SendAbort::new(),
        })
    }

    pub(super) fn fault(&self) -> Option<StreamFault> {
        self.fault.lock().ok().and_then(|guard| *guard)
    }

    /// The first failure sticks.
    pub(super) fn record_fault(&self, fault: StreamFault) {
        if let Ok(mut guard) = self.fault.lock() {
            if guard.is_none() {
                *guard = Some(fault);
            }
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
/// its byte reservation) and reported as `E_BACKPRESSURE_TIMEOUT`; a closed
/// queue means the bridge is gone, which is a reset stream.
pub(super) async fn enqueue_before(
    tx: &mpsc::Sender<StreamCmd>,
    cmd: StreamCmd,
    deadline: Option<tokio::time::Instant>,
) -> Result<()> {
    let sent = match remaining_until(deadline) {
        None => tx.send(cmd).await,
        Some(left) => match tokio::time::timeout(left, tx.send(cmd)).await {
            Ok(sent) => sent,
            Err(_) => return Err(wt_from_reason("E_BACKPRESSURE_TIMEOUT")),
        },
    };
    sent.map_err(|_| wt_from_reason("E_STREAM_RESET"))
}

/// The point by which one admission step (reservation or enqueue) must finish.
pub(super) fn admission_deadline(budget: Option<&StreamBudget>) -> Option<tokio::time::Instant> {
    budget.map(|b| {
        tokio::time::Instant::now() + tokio::time::Duration::from_millis(b.backpressure_timeout_ms)
    })
}

/// Commands sent from JS to the write bridge task. A reset is not one of them:
/// it is signalled through [`SendAbort`] so it cannot queue behind stalled data.
pub enum StreamCmd {
    /// Outbound stream data carrying its own byte-budget reservation, so a
    /// buffered write released on teardown cannot leak the budget.
    Data(StreamChunk),
    Finish,
    FinishWithAck(oneshot::Sender<std::result::Result<(), StreamFault>>),
}

pub(super) type WriteErrorSlot = Arc<WriteState>;
/// Shared slot for the read half's failure (E_STREAM_RESET, E_SESSION_CLOSED).
pub(super) type ReadErrorSlot = Arc<Mutex<Option<StreamFault>>>;
pub(super) type ReadBridgeParts = (
    mpsc::Receiver<StreamChunk>,
    oneshot::Sender<u32>,
    Option<ReadErrorSlot>,
);
