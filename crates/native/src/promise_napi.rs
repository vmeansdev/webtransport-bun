//! A promise settled from any thread that stays safe when its environment
//! goes first.
//!
//! napi-rs settles an `async fn` method's promise, and one from
//! `Env::spawn_future`, through a threadsafe function it gives no finalizer,
//! so settling it after the environment is torn down (a Node worker
//! terminated while the call is in flight) uses a function the host has
//! freed, and Node aborts the process. This promise settles through a napi-rs
//! `ThreadsafeFunction`, which its finalizer marks aborted at teardown: a
//! settle after that is refused and touches nothing.

use std::future::Future;

use napi::bindgen_prelude::ToNapiValue;
use napi::threadsafe_function::{
    ErrorStrategy, ThreadSafeCallContext, ThreadsafeFunction, ThreadsafeFunctionCallMode,
};
use napi::{Env, JsError, JsObject, JsUnknown, NapiRaw, NapiValue, Result};

/// Settles its promise once with a `T`, made into a JS value on the JS
/// thread. Dropped unsettled, because the task holding it panicked or never
/// ran, it rejects with the reason it was made with.
pub(crate) struct Settle<T: ToNapiValue + Send + 'static = ()> {
    tsfn: Option<ThreadsafeFunction<Result<T>, ErrorStrategy::Fatal>>,
    unsettled: &'static str,
}

impl<T: ToNapiValue + Send + 'static> Settle<T> {
    pub(crate) fn settle(mut self, outcome: Result<T>) {
        self.send(outcome);
    }

    /// False when the promise was already rejected because no settling
    /// function could be made: settling this one does nothing.
    fn is_live(&self) -> bool {
        self.tsfn.is_some()
    }

    fn send(&mut self, outcome: Result<T>) {
        if let Some(tsfn) = self.tsfn.take() {
            let status = tsfn.call(outcome, ThreadsafeFunctionCallMode::NonBlocking);
            if status == napi::Status::Closing {
                forget_closing(tsfn);
            }
            crate::report_tsfn_status("promise", status);
        }
    }
}

/// A settle refused because the environment is closing: Node takes back the
/// function's reference with the refused call, so napi-rs releasing it again
/// on drop fails, and napi-rs asserts that it does not. The host's finalizer
/// frees the function itself; this keeps only napi-rs's handle, once per
/// promise left at a teardown.
#[expect(
    clippy::mem_forget,
    reason = "the host already took back the reference napi-rs's drop would release"
)]
fn forget_closing<T: 'static>(tsfn: ThreadsafeFunction<T, ErrorStrategy::Fatal>) {
    std::mem::forget(tsfn);
}

impl<T: ToNapiValue + Send + 'static> Drop for Settle<T> {
    fn drop(&mut self) {
        self.send(Err(napi::Error::from_reason(self.unsettled)));
    }
}

/// `Env::spawn_future`, settled through a [`Settle`].
pub(crate) trait SpawnSettled {
    /// Runs `fut` on the N-API runtime, where `Env::spawn_future` runs it,
    /// and settles the returned promise with its output; `unsettled` is the
    /// rejection if the task ends without settling it. The future must own
    /// what it uses: it can outlive the handle and the environment that made
    /// it.
    fn spawn_settled<T, F>(&self, unsettled: &'static str, fut: F) -> Result<JsObject>
    where
        T: ToNapiValue + Send + 'static,
        F: Future<Output = Result<T>> + Send + 'static;
}

impl SpawnSettled for Env {
    fn spawn_settled<T, F>(&self, unsettled: &'static str, fut: F) -> Result<JsObject>
    where
        T: ToNapiValue + Send + 'static,
        F: Future<Output = Result<T>> + Send + 'static,
    {
        let (promise, settle) = promise(self, unsettled)?;
        if settle.is_live() {
            napi::bindgen_prelude::spawn(async move { settle.settle(fut.await) });
        }
        Ok(promise)
    }
}

/// The promise's deferred, settled only on the JS thread it belongs to.
#[derive(Clone, Copy)]
struct Deferred(napi::sys::napi_deferred);

#[expect(
    unsafe_code,
    reason = "a napi deferred is a raw pointer; it moves to the runtime only inside the threadsafe function's callback"
)]
// SAFETY: the pointer is only dereferenced by napi on the JS thread, in the
// threadsafe function's callback, which is where napi-rs runs that closure.
unsafe impl Send for Deferred {}

/// A pending promise and what settles it. `unsettled` is the rejection a
/// `Settle` dropped without settling gives.
///
/// Fails, so the caller throws, only when the environment cannot make a
/// promise at all. Once it has one, the promise is what reports a failure: a
/// settling function that cannot be made rejects it here, and the `Settle`
/// returned then settles nothing.
#[expect(
    unsafe_code,
    reason = "napi-rs makes a promise only with a deferred it settles through an unguarded threadsafe function"
)]
pub(crate) fn promise<T: ToNapiValue + Send + 'static>(
    env: &Env,
    unsettled: &'static str,
) -> Result<(JsObject, Settle<T>)> {
    let mut deferred = std::ptr::null_mut();
    let mut raw = std::ptr::null_mut();
    // SAFETY: `env` is this call's live environment, on its JS thread.
    napi::check_status!(unsafe {
        napi::sys::napi_create_promise(env.raw(), &mut deferred, &mut raw)
    })?;
    // SAFETY: napi_create_promise just returned `raw` as a promise of `env`.
    let promise = unsafe { JsObject::from_raw_unchecked(env.raw(), raw) };
    let deferred = Deferred(deferred);
    let tsfn = match settler::<T>(env, deferred) {
        Ok(tsfn) => Some(tsfn),
        Err(err) => {
            // The callback holding the deferred never ran, so this is its
            // one settle.
            settle_deferred::<T>(env, deferred, Err(err));
            None
        }
    };
    Ok((promise, Settle { tsfn, unsettled }))
}

fn settler<T: ToNapiValue + Send + 'static>(
    env: &Env,
    deferred: Deferred,
) -> Result<ThreadsafeFunction<Result<T>, ErrorStrategy::Fatal>> {
    let target = env.create_function("wtSettle", settle_noop)?;
    let mut deferred = Some(deferred);
    target.create_threadsafe_function(0, move |ctx: ThreadSafeCallContext<Result<T>>| {
        if let Some(deferred) = deferred.take() {
            settle_deferred(&ctx.env, deferred, ctx.value);
        }
        Ok(Vec::<JsUnknown>::new())
    })
}

/// On the JS thread. A value that cannot be made rejects the promise with
/// why, as napi-rs does; a rejection that cannot be made (the environment is
/// going) leaves it pending, where nothing can observe it.
#[expect(
    unsafe_code,
    reason = "settling a raw deferred has no safe napi-rs call; each napi call is one block"
)]
fn settle_deferred<T: ToNapiValue>(env: &Env, deferred: Deferred, outcome: Result<T>) {
    // SAFETY: `env` is the environment of this callback's scope, on its JS
    // thread, where a JS value may be made.
    let value = outcome.and_then(|value| unsafe { T::to_napi_value(env.raw(), value) });
    match value {
        Ok(value) => {
            // SAFETY: the deferred is this environment's and settled once.
            let _ = unsafe { napi::sys::napi_resolve_deferred(env.raw(), deferred.0, value) };
        }
        Err(err) => {
            // SAFETY: the value belongs to this callback's scope.
            let error = unsafe { rejection(env, err).raw() };
            // SAFETY: the deferred is this environment's and settled once.
            let _ = unsafe { napi::sys::napi_reject_deferred(env.raw(), deferred.0, error) };
        }
    }
}

/// The error an `async fn` method rejects with: napi-rs sets its `code` to the
/// status, `"GenericFailure"` for a reason-only error, which callers may read.
fn rejection(env: &Env, err: napi::Error) -> JsUnknown {
    JsError::from(err).into_unknown(*env)
}

/// The JS target a threadsafe function needs; the native callback above does
/// the work, so this does nothing.
#[expect(
    unsafe_code,
    reason = "a threadsafe function needs a raw N-API callback as its JS target; it touches nothing"
)]
unsafe extern "C" fn settle_noop(
    _env: napi::sys::napi_env,
    _info: napi::sys::napi_callback_info,
) -> napi::sys::napi_value {
    std::ptr::null_mut()
}
