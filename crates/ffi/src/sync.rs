//! The locks of the completion queue, so the `model` tests can run the same
//! code with every interleaving under shuttle's control.

#[cfg(feature = "model")]
pub(crate) use model::*;
#[cfg(not(feature = "model"))]
pub(crate) use real::*;

#[cfg(not(feature = "model"))]
mod real {
    use std::time::Instant;

    pub(crate) use parking_lot::{Condvar, Mutex, MutexGuard, RwLock};
    pub(crate) use std::sync::atomic::AtomicU8;

    /// Waits to be notified, or until `deadline`; true if that has passed.
    pub(crate) fn wait<'a, T>(
        condvar: &Condvar,
        mut guard: MutexGuard<'a, T>,
        deadline: Option<Instant>,
    ) -> (MutexGuard<'a, T>, bool) {
        let late = match deadline {
            None => {
                condvar.wait(&mut guard);
                false
            }
            Some(deadline) => condvar.wait_until(&mut guard, deadline).timed_out(),
        };
        (guard, late)
    }
}

/// parking_lot's calls over shuttle's types, which are shaped like the
/// standard library's. A poisoned lock fails the model.
#[cfg(feature = "model")]
#[expect(clippy::unwrap_used, reason = "test support")]
mod model {
    use std::time::Instant;

    pub(crate) use shuttle::sync::atomic::AtomicU8;
    pub(crate) use shuttle::sync::{Condvar, MutexGuard};

    pub(crate) struct Mutex<T>(shuttle::sync::Mutex<T>);

    impl<T> Mutex<T> {
        pub(crate) fn new(value: T) -> Self {
            Self(shuttle::sync::Mutex::new(value))
        }

        pub(crate) fn lock(&self) -> MutexGuard<'_, T> {
            self.0.lock().unwrap()
        }
    }

    pub(crate) struct RwLock<T>(shuttle::sync::RwLock<T>);

    impl<T> RwLock<T> {
        pub(crate) fn new(value: T) -> Self {
            Self(shuttle::sync::RwLock::new(value))
        }

        pub(crate) fn read(&self) -> shuttle::sync::RwLockReadGuard<'_, T> {
            self.0.read().unwrap()
        }

        pub(crate) fn write(&self) -> shuttle::sync::RwLockWriteGuard<'_, T> {
            self.0.write().unwrap()
        }
    }

    /// The model has no clock: a wait with a deadline is one without.
    pub(crate) fn wait<'a, T>(
        condvar: &Condvar,
        guard: MutexGuard<'a, T>,
        _deadline: Option<Instant>,
    ) -> (MutexGuard<'a, T>, bool) {
        (condvar.wait(guard).unwrap(), false)
    }
}
