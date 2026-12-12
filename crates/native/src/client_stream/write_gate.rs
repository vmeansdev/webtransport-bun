//! One write at a time per send half: the gate a write holds from its first
//! piece to its last, and what its exit does to the half.

use super::state::session_closed_error;
use super::write_admit::WriteTarget;
use crate::stream_fault::{StreamFault, E_SESSION_CLOSED};
use napi::Result;
use std::future::Future;
use std::sync::atomic::Ordering;
use tokio::sync::{Mutex, MutexGuard};
use tokio::time::Instant;

const E_BACKPRESSURE_TIMEOUT: &str = "E_BACKPRESSURE_TIMEOUT";

/// The RESET_STREAM code for a half a failed write left truncated: the one
/// the JS layer resets with after a write fails with a local error.
const TRUNCATED_RESET_CODE: u32 = 0;

/// Writes on one half take it first come, by the first poll of their future
/// (tokio's mutex is fair), and hold it for the whole write, so pieces of two
/// writes never interleave and the session line holds one place per half.
#[derive(Default)]
pub(super) struct WriteGate {
    lock: Mutex<()>,
}

/// A write holding its half's gate. Dropped, on success, on failure or with
/// the write's future, it gives the gate up; a write that leaves part of
/// itself queued first ends the half, so nothing can follow truncated data.
pub(super) struct WriteTurn<'a> {
    target: WriteTarget<'a>,
    admitted: bool,
    complete: bool,
    fault: Option<StreamFault>,
    _held: MutexGuard<'a, ()>,
}

impl WriteGate {
    #[cfg(test)]
    pub(super) fn is_free(&self) -> bool {
        self.lock.try_lock().is_ok()
    }
}

impl<'a> WriteTurn<'a> {
    /// Wait for the half's gate. A waiter settles at once when the half or
    /// the session ends, and fails with `E_BACKPRESSURE_TIMEOUT` at
    /// `deadline` (the first piece's) after one last try.
    pub(super) async fn take(
        target: WriteTarget<'a>,
        deadline: Option<Instant>,
    ) -> Result<WriteTurn<'a>> {
        let gate = &target.state.gate.lock;
        let held = match gate.try_lock() {
            Ok(held) => held,
            Err(_) => wait_for(target, gate, deadline).await?,
        };
        Ok(Self {
            target,
            admitted: false,
            complete: false,
            fault: None,
            _held: held,
        })
    }

    /// Part of this write is in the half's queue.
    pub(super) fn admitted(&mut self) {
        self.admitted = true;
    }

    /// Record how the write ended and hand the outcome back. A write that
    /// failed after a prefix keeps its own error as the half's fault, so later
    /// writes report it.
    pub(super) fn end(mut self, outcome: Result<()>) -> Result<()> {
        match &outcome {
            Ok(()) => self.complete = true,
            Err(error) => {
                self.fault = [E_BACKPRESSURE_TIMEOUT, E_SESSION_CLOSED]
                    .into_iter()
                    .find(|code| error.reason.starts_with(code))
                    .map(StreamFault::Code);
            }
        }
        outcome
    }
}

impl Drop for WriteTurn<'_> {
    fn drop(&mut self) {
        if self.admitted && !self.complete {
            self.target.finished.store(true, Ordering::Release);
            if let Some(fault) = self.fault {
                self.target.state.record_fault(fault);
            }
            self.target.state.abort(TRUNCATED_RESET_CODE);
        }
    }
}

async fn wait_for<'a>(
    target: WriteTarget<'a>,
    gate: &'a Mutex<()>,
    deadline: Option<Instant>,
) -> Result<MutexGuard<'a, ()>> {
    let ended = target.state.ended.notified();
    let closing = optional(target.budget.map(|b| b.session_metrics.lifecycle.closing()));
    let expiry = optional(deadline.map(tokio::time::sleep_until));
    let lock = gate.lock();
    tokio::pin!(ended, closing, expiry, lock);
    if target.ended() {
        return Err(target.ended_error());
    }
    if target
        .budget
        .is_some_and(|b| b.session_metrics.lifecycle.is_closed())
    {
        return Err(session_closed_error());
    }
    tokio::select! {
        biased;
        _ = &mut ended => Err(target.ended_error()),
        _ = &mut closing => Err(session_closed_error()),
        held = &mut lock => Ok(held),
        _ = &mut expiry => {
            if let Ok(held) = gate.try_lock() {
                return Ok(held);
            }
            if let Some(b) = target.budget {
                b.note_backpressure_timeout();
            }
            Err(crate::error::from_reason(E_BACKPRESSURE_TIMEOUT))
        }
    }
}

/// `fut`, or a future that never resolves.
async fn optional<F: Future>(fut: Option<F>) -> F::Output {
    match fut {
        Some(fut) => fut.await,
        None => std::future::pending().await,
    }
}
