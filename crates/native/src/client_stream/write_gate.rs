//! One write at a time per send half: the gate a write holds from its first
//! piece to its last, what its exit does to the half, and when a FIN may be
//! queued.

use super::state::{SendAbort, session_closed_error};
use super::write_admit::WriteTarget;
use crate::stream_fault::{E_SESSION_CLOSED, StreamFault};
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
///
/// The FIN is decided under `fin`, never by trying the gate: a FIN is queued
/// only while no write is active, and no write becomes active after it.
#[derive(Default)]
pub(super) struct WriteGate {
    lock: Mutex<()>,
    fin: std::sync::Mutex<FinState>,
}

/// Where a half's FIN stands, and whether a write holds the half. Once the
/// FIN is wanted no write starts, so a write and a queued FIN never coexist.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum FinState {
    #[default]
    Idle,
    Writing,
    /// `finish()` ran during a write; the write's exit claims the FIN.
    WritingFinWanted,
    /// Wanted with no write active, but not claimed: a reset fired.
    FinWanted,
    FinQueued,
}

impl FinState {
    /// A sync `finish()`: true when the caller queues the FIN now.
    fn finish(&mut self, abort: &SendAbort) -> bool {
        *self = match *self {
            Self::Idle | Self::FinWanted => Self::FinWanted,
            Self::Writing | Self::WritingFinWanted => Self::WritingFinWanted,
            Self::FinQueued => Self::FinQueued,
        };
        self.claim_if_idle(abort)
    }

    /// A write takes the half; refused once the FIN is wanted.
    fn begin_write(&mut self) -> bool {
        match *self {
            Self::Idle | Self::Writing => {
                *self = Self::Writing;
                true
            }
            Self::WritingFinWanted | Self::FinWanted | Self::FinQueued => false,
        }
    }

    /// A write let go of the half: true when it queues the FIN it deferred.
    fn end_write(&mut self, abort: &SendAbort) -> bool {
        *self = match *self {
            Self::Idle | Self::Writing => Self::Idle,
            Self::WritingFinWanted | Self::FinWanted => Self::FinWanted,
            Self::FinQueued => Self::FinQueued,
        };
        self.claim_if_idle(abort)
    }

    /// A writer woken by finish() can reset and exit before finish() claims
    /// the FIN. Both claimants must check the reset while holding this lock.
    fn claim_if_idle(&mut self, abort: &SendAbort) -> bool {
        let queue = *self == Self::FinWanted && abort.code().is_none();
        if queue {
            *self = Self::FinQueued;
        }
        queue
    }
}

/// A write holding its half's gate. Dropped, on success, on failure or with
/// the write's future, it gives the gate up; a write that leaves part of
/// itself queued first ends the half, so nothing can follow truncated data.
pub(super) struct WriteTurn<'a> {
    target: WriteTarget<'a>,
    admitted: bool,
    complete: bool,
    waited: bool,
    fault: Option<StreamFault>,
    _held: MutexGuard<'a, ()>,
}

impl WriteGate {
    #[cfg(test)]
    pub(super) fn is_free(&self) -> bool {
        self.lock.try_lock().is_ok()
    }

    /// Poison-tolerant: every change under it is a few plain stores.
    fn fin(&self) -> std::sync::MutexGuard<'_, FinState> {
        self.fin.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// A sync `finish()`: the FIN is wanted from now on. True when the caller
    /// queues it now; false when a write is active (its exit queues it, or
    /// resets the half if it leaves a prefix), a reset fired, or a FIN is
    /// already queued.
    pub(super) fn finish(&self, abort: &SendAbort) -> bool {
        self.fin().finish(abort)
    }

    /// `finishWait`: wait for the write in flight, if any, to end, then claim
    /// the FIN, which the caller queues (with its ack) before letting go of
    /// the returned gate. Fails with `E_BACKPRESSURE_TIMEOUT` at `deadline`,
    /// or once the session ends.
    pub(super) async fn hold_for_finish<'a>(
        &'a self,
        target: WriteTarget<'a>,
        deadline: Option<Instant>,
    ) -> Result<MutexGuard<'a, ()>> {
        let held = match self.lock.try_lock() {
            Ok(held) => held,
            Err(_) => wait_for(target, &self.lock, deadline, false).await?,
        };
        *self.fin() = FinState::FinQueued;
        Ok(held)
    }
}

/// Why a write stopped admitting pieces.
pub(super) enum WriteError {
    /// A timeout or the session's end: the half keeps it as its fault when
    /// the write was cut short after a prefix.
    Fault(StreamFault),
    /// Reported to this write only.
    Only(napi::Error),
}

impl WriteError {
    pub(super) const TIMEOUT: Self = Self::Fault(StreamFault::Code(E_BACKPRESSURE_TIMEOUT));
    pub(super) const SESSION_CLOSED: Self = Self::Fault(StreamFault::Code(E_SESSION_CLOSED));
}

impl From<napi::Error> for WriteError {
    fn from(error: napi::Error) -> Self {
        Self::Only(error)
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
        let (held, waited) = match gate.try_lock() {
            Ok(held) => (held, false),
            Err(_) => {
                note_write_wait(&target);
                (wait_for(target, gate, deadline, true).await?, true)
            }
        };
        if !target.state.gate.fin().begin_write() {
            return Err(target.ended_error());
        }
        Ok(Self {
            target,
            admitted: false,
            complete: false,
            waited,
            fault: None,
            _held: held,
        })
    }

    /// Part of this write is in the half's queue.
    pub(super) fn admitted(&mut self) {
        self.admitted = true;
    }

    /// Part of this write has to wait to be admitted: counted once per write.
    pub(super) fn waits(&mut self) {
        if !std::mem::replace(&mut self.waited, true) {
            note_write_wait(&self.target);
        }
    }

    /// Record how the write ended and hand the outcome back. A write that
    /// failed after a prefix keeps its timeout or session end as the half's
    /// fault, so later writes report it.
    pub(super) fn end(mut self, outcome: std::result::Result<(), WriteError>) -> Result<()> {
        match outcome {
            Ok(()) => {
                self.complete = true;
                Ok(())
            }
            Err(WriteError::Fault(fault)) => {
                self.fault = Some(fault);
                Err(fault.into_napi())
            }
            Err(WriteError::Only(error)) => Err(error),
        }
    }
}

impl Drop for WriteTurn<'_> {
    fn drop(&mut self) {
        let state = self.target.state;
        let truncated = self.admitted && !self.complete;
        if truncated {
            self.target.finished.store(true, Ordering::Release);
            if let Some(fault) = self.fault {
                state.record_fault(fault);
            }
            state.abort(TRUNCATED_RESET_CODE);
        }
        let queue_fin = state.gate.fin().end_write(&state.abort);
        if queue_fin {
            state.send_finish(self.target.tx);
        }
    }
}

/// A stream write had to wait to be admitted: `streamWriteWaitCount`.
fn note_write_wait(target: &WriteTarget<'_>) {
    if let Some(b) = target.budget {
        b.session_metrics
            .stream_write_wait_count
            .fetch_add(1, Ordering::Relaxed);
        b.server_metrics
            .stream_write_wait_count
            .fetch_add(1, Ordering::Relaxed);
    }
}

/// A stream write failed at its own deadline: logged, and counted in
/// `streamWriteTimeoutCount`.
pub(super) fn note_write_timeout(target: &WriteTarget<'_>) {
    if let Some(b) = target.budget {
        b.note_backpressure_timeout();
        b.session_metrics
            .stream_write_timeout_count
            .fetch_add(1, Ordering::Relaxed);
        b.server_metrics
            .stream_write_timeout_count
            .fetch_add(1, Ordering::Relaxed);
    }
}

/// Wait for `gate`. A `write` also settles as soon as the half ends (a
/// finish waiting for the gate has itself ended the half), and its expiry is
/// the write's timeout.
async fn wait_for<'a>(
    target: WriteTarget<'a>,
    gate: &'a Mutex<()>,
    deadline: Option<Instant>,
    write: bool,
) -> Result<MutexGuard<'a, ()>> {
    let ended = optional(write.then(|| target.state.ended.notified()));
    let closing = optional(target.budget.map(|b| b.session_metrics.lifecycle.closing()));
    let expiry = optional(deadline.map(tokio::time::sleep_until));
    let lock = gate.lock();
    tokio::pin!(ended, closing, expiry, lock);
    if write && target.ended() {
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
            match (write, target.budget) {
                (true, _) => note_write_timeout(&target),
                (false, Some(b)) => b.note_backpressure_timeout(),
                (false, None) => {}
            }
            Err(crate::error::from_reason(E_BACKPRESSURE_TIMEOUT))
        }
    }
}

/// `fut`, or a future that never resolves.
pub(super) async fn optional<F: Future>(fut: Option<F>) -> F::Output {
    match fut {
        Some(fut) => fut.await,
        None => std::future::pending().await,
    }
}

#[cfg(test)]
#[path = "write_gate_tests.rs"]
mod tests;
