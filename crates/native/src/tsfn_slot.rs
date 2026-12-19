//! A threadsafe function its environment's teardown can take back.
//!
//! A napi-rs threadsafe function is released wherever its last copy drops,
//! usually on a runtime thread after the call that ended its owner. Once the
//! environment that owns it is being torn down, that release races the host's
//! own teardown of the function, and napi-rs panics on a refused release. Kept
//! in a slot, the function can be taken by the environment's cleanup hook and
//! aborted there, on the JS thread, so no other thread touches it afterwards.

use napi::threadsafe_function::{ErrorStrategy, ThreadsafeFunction};
use std::sync::{Mutex, MutexGuard};

/// What the slot does with a function the environment takes back.
pub(crate) trait Abort: Send {
    fn abort(self);
}

impl<T: 'static> Abort for ThreadsafeFunction<T, ErrorStrategy::Fatal> {
    fn abort(self) {
        // The host finalized it already: dropping it releases nothing.
        if self.aborted() {
            return;
        }
        let keep = self.clone();
        if ThreadsafeFunction::abort(self).is_err() {
            // The host refused the release, so this copy is no longer counted
            // and the release napi-rs makes on drop would panic. Leaking it
            // is the only release that cannot.
            let _leaked = std::mem::ManuallyDrop::new(keep);
        }
    }
}

/// One function, until its owner drops it or its environment takes it back.
pub(crate) struct TsfnSlot<F> {
    tsfn: Mutex<Option<F>>,
}

impl<F: Abort> TsfnSlot<F> {
    pub(crate) fn new(tsfn: F) -> Self {
        Self {
            tsfn: Mutex::new(Some(tsfn)),
        }
    }

    // A panic under the lock leaves the slot as it was: the function or none.
    fn lock(&self) -> MutexGuard<'_, Option<F>> {
        self.tsfn.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Runs `call` on the function, or returns `None` once it is gone.
    pub(crate) fn with<R>(&self, call: impl FnOnce(&F) -> R) -> Option<R> {
        self.lock().as_ref().map(call)
    }

    /// The owner is done with it: released here, as a drop would.
    pub(crate) fn release(&self) {
        let tsfn = self.lock().take();
        drop(tsfn);
    }

    /// The environment is being torn down: abort it on this thread.
    pub(crate) fn take_back(&self) {
        let tsfn = self.lock().take();
        if let Some(tsfn) = tsfn {
            tsfn.abort();
        }
    }
}

/// What an environment's cleanup hook takes back from a server or session.
/// Unwind safe, as the handles that hold one are: a panic leaves a slot
/// holding its function or none.
pub(crate) trait Abandon: Send + Sync + std::panic::RefUnwindSafe {
    fn abandon(&self);
}

impl<F: Abort + 'static> Abandon for TsfnSlot<F> {
    fn abandon(&self) {
        self.take_back();
    }
}

#[cfg(test)]
#[path = "tsfn_slot_tests.rs"]
mod tests;
