//! A promise settled from any thread that stays safe when its environment
//! goes first.
//!
//! An `async fn` napi method settles its promise through a threadsafe function
//! napi-rs gives no finalizer, so settling it after the environment is torn
//! down (a Node worker terminated while the call is in flight) uses a function
//! the host has freed, and Node aborts the process. This promise settles
//! through a napi-rs `ThreadsafeFunction`, which its finalizer marks aborted at
//! teardown: a settle after that is refused and touches nothing.

use napi::threadsafe_function::{
    ErrorStrategy, ThreadSafeCallContext, ThreadsafeFunction, ThreadsafeFunctionCallMode,
};
use napi::{Env, JsError, JsObject, JsUnknown, NapiRaw, NapiValue, Result};

type Outcome = std::result::Result<(), String>;

/// Settles its promise once. Dropped unsettled, because the task holding it
/// panicked or never ran, it rejects with the reason it was made with.
pub(crate) struct Settle {
    tsfn: Option<ThreadsafeFunction<Outcome, ErrorStrategy::Fatal>>,
    unsettled: &'static str,
}

impl Settle {
    pub(crate) fn settle(mut self, outcome: Outcome) {
        self.send(outcome);
    }

    fn send(&mut self, outcome: Outcome) {
        if let Some(tsfn) = self.tsfn.take() {
            let status = tsfn.call(outcome, ThreadsafeFunctionCallMode::NonBlocking);
            crate::report_tsfn_status("promise", status);
        }
    }
}

impl Drop for Settle {
    fn drop(&mut self) {
        self.send(Err(self.unsettled.to_string()));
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
pub(crate) fn promise(env: &Env, unsettled: &'static str) -> Result<(JsObject, Settle)> {
    let mut deferred = std::ptr::null_mut();
    let mut raw = std::ptr::null_mut();
    // SAFETY: `env` is this call's live environment, on its JS thread.
    napi::check_status!(unsafe {
        napi::sys::napi_create_promise(env.raw(), &mut deferred, &mut raw)
    })?;
    // SAFETY: napi_create_promise just returned `raw` as a promise of `env`.
    let promise = unsafe { JsObject::from_raw_unchecked(env.raw(), raw) };
    let deferred = Deferred(deferred);
    let tsfn = match settler(env, deferred) {
        Ok(tsfn) => Some(tsfn),
        Err(err) => {
            // The callback holding the deferred never ran, so this is its
            // one settle.
            settle_deferred(env, deferred, Err(err.reason));
            None
        }
    };
    Ok((promise, Settle { tsfn, unsettled }))
}

fn settler(
    env: &Env,
    deferred: Deferred,
) -> Result<ThreadsafeFunction<Outcome, ErrorStrategy::Fatal>> {
    let target = env.create_function("wtSettle", settle_noop)?;
    let mut deferred = Some(deferred);
    target.create_threadsafe_function(0, move |ctx: ThreadSafeCallContext<Outcome>| {
        if let Some(deferred) = deferred.take() {
            settle_deferred(&ctx.env, deferred, ctx.value);
        }
        Ok(Vec::<JsUnknown>::new())
    })
}

/// On the JS thread. A value that cannot be made (the environment is going)
/// leaves the promise pending; nothing can observe it then.
#[expect(
    unsafe_code,
    reason = "settling a raw deferred has no safe napi-rs call; each napi call is one block"
)]
fn settle_deferred(env: &Env, deferred: Deferred, outcome: Outcome) {
    match outcome {
        Ok(()) => {
            if let Ok(value) = env.get_undefined() {
                // SAFETY: the value belongs to this callback's scope.
                let value = unsafe { value.raw() };
                // SAFETY: the deferred is this environment's and settled once.
                let _ = unsafe { napi::sys::napi_resolve_deferred(env.raw(), deferred.0, value) };
            }
        }
        Err(reason) => {
            if let Ok(error) = rejection(env, reason) {
                // SAFETY: the value belongs to this callback's scope.
                let error = unsafe { error.raw() };
                // SAFETY: the deferred is this environment's and settled once.
                let _ = unsafe { napi::sys::napi_reject_deferred(env.raw(), deferred.0, error) };
            }
        }
    }
}

/// The error an `async fn` method rejects with: napi-rs sets its `code` to the
/// status, `"GenericFailure"`, which callers may read.
fn rejection(env: &Env, reason: String) -> Result<JsUnknown> {
    Ok(JsError::from(napi::Error::from_reason(reason)).into_unknown(*env))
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
