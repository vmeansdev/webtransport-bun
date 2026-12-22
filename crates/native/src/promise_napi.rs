//! A promise settled from any thread that stays safe when its environment
//! goes first.
//!
//! napi-rs settles an `async fn` method's promise, and one from
//! `Env::spawn_future`, through a threadsafe function it gives no finalizer,
//! so settling it after the environment is torn down (a Node worker
//! terminated while the call is in flight) uses a function the host has
//! freed, and Node aborts the process. This promise settles through a
//! threadsafe function made the same way, with no JavaScript target, and with
//! a finalizer that marks it gone: a settle after that touches nothing.

use std::future::Future;
use std::marker::PhantomData;
use std::sync::{Arc, Mutex, PoisonError};

use crate::error::WtResult;
use crate::napi_error::IntoNapi;
use napi::bindgen_prelude::ToNapiValue;
use napi::sys::{napi_env, napi_threadsafe_function};
use napi::{Env, JsError, JsObject, JsUnknown, NapiRaw, NapiValue, Result};

/// Settles its promise once with a `T`, made into a JS value on the JS
/// thread. Dropped unsettled, because the task holding it panicked or never
/// ran, it rejects with the reason it was made with.
pub(crate) struct Settle<T: ToNapiValue + Send + 'static = ()> {
    settler: Option<Settler>,
    unsettled: &'static str,
    _value: PhantomData<fn(T)>,
}

impl<T: ToNapiValue + Send + 'static> Settle<T> {
    pub(crate) fn settle(mut self, outcome: WtResult<T>) {
        self.send(outcome.into_napi());
    }

    /// False when the promise was already rejected because no settling
    /// function could be made: settling this one does nothing.
    fn is_live(&self) -> bool {
        self.settler.is_some()
    }

    #[expect(
        unsafe_code,
        reason = "calling and releasing a raw threadsafe function; each napi call is one block"
    )]
    fn send(&mut self, outcome: Result<T>) {
        let Some(settler) = self.settler.take() else {
            return;
        };
        // Held across the call and the release, so the environment's
        // teardown cannot free the function between them.
        let gone = settler.gone.lock().unwrap_or_else(PoisonError::into_inner);
        if *gone {
            return;
        }
        // Check the unsafe precondition in debug builds. A stale N-API
        // handle need not crash on every allocator or runtime.
        debug_assert!(!*gone, "settling through a finalized threadsafe function");
        let data = Box::into_raw(Box::new(outcome));
        // SAFETY: the function is live (its finalizer has not run, and cannot
        // until the lock is released) and this is its one call.
        let status = napi::Status::from(unsafe {
            napi::sys::napi_call_threadsafe_function(
                settler.tsfn,
                data.cast(),
                napi::sys::ThreadsafeFunctionCallMode::nonblocking,
            )
        });
        if status != napi::Status::Ok {
            // SAFETY: refused, so the callback never takes the box back.
            drop(unsafe { Box::from_raw(data) });
        }
        // A settle refused because the environment is closing hands the
        // function's one thread back with it: releasing it again is an error.
        if status != napi::Status::Closing {
            // SAFETY: as above; this thread's one release.
            unsafe {
                napi::sys::napi_release_threadsafe_function(
                    settler.tsfn,
                    napi::sys::ThreadsafeFunctionReleaseMode::release,
                );
            }
        }
        crate::tsfn_status::report_tsfn_status("promise", status);
    }
}

impl<T: ToNapiValue + Send + 'static> Drop for Settle<T> {
    fn drop(&mut self) {
        self.send(Err(napi::Error::from_reason(self.unsettled)));
    }
}

/// One promise's threadsafe function, and whether the host has finalized it.
struct Settler {
    tsfn: napi_threadsafe_function,
    gone: Arc<Mutex<bool>>,
}

#[expect(
    unsafe_code,
    reason = "a threadsafe function handle is a raw pointer napi lets any thread call and release"
)]
// SAFETY: napi_call_threadsafe_function and napi_release_threadsafe_function
// may be called from any thread; `gone` keeps them off a freed function.
unsafe impl Send for Settler {}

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
        F: Future<Output = WtResult<T>> + Send + 'static;
}

impl SpawnSettled for Env {
    fn spawn_settled<T, F>(&self, unsettled: &'static str, fut: F) -> Result<JsObject>
    where
        T: ToNapiValue + Send + 'static,
        F: Future<Output = WtResult<T>> + Send + 'static,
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
    let settler = match settler::<T>(env, deferred) {
        Ok(settler) => Some(settler),
        Err(err) => {
            // The callback holding the deferred never ran, so this is its
            // one settle.
            settle_deferred::<T>(env, deferred, Err(err));
            None
        }
    };
    Ok((
        promise,
        Settle {
            settler,
            unsettled,
            _value: PhantomData,
        },
    ))
}

/// A threadsafe function with no JavaScript target, as napi-rs makes for its
/// own promises, whose callback settles `deferred` and whose finalizer marks
/// it gone.
#[expect(
    unsafe_code,
    reason = "napi-rs has no threadsafe function without a JS target; each napi call is one block"
)]
fn settler<T: ToNapiValue + Send + 'static>(env: &Env, deferred: Deferred) -> Result<Settler> {
    let mut name = std::ptr::null_mut();
    // SAFETY: `env` is live, on its JS thread; the name is valid UTF-8.
    napi::check_status!(unsafe {
        napi::sys::napi_create_string_utf8(env.raw(), c"wtSettle".as_ptr(), 8, &mut name)
    })?;
    let gone = Arc::new(Mutex::new(false));
    let finalize_data = Arc::into_raw(Arc::clone(&gone)).cast_mut();
    let mut tsfn = std::ptr::null_mut();
    // SAFETY: as above. No JS function is given, so the callback is what runs;
    // the finalizer takes back `finalize_data`, and the context is the
    // deferred the callback settles.
    let status = unsafe {
        napi::sys::napi_create_threadsafe_function(
            env.raw(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            name,
            0,
            1,
            finalize_data.cast(),
            Some(mark_gone),
            deferred.0.cast(),
            Some(settle_on_js_thread::<T>),
            &mut tsfn,
        )
    };
    if let Err(err) = napi::check_status!(status) {
        // SAFETY: never handed to a function, so taken back once, here.
        drop(unsafe { Arc::from_raw(finalize_data) });
        return Err(err);
    }
    Ok(Settler { tsfn, gone })
}

/// The finalizer, on the JS thread, once the function is released or its
/// environment is torn down: after it, the function is freed.
#[expect(
    unsafe_code,
    reason = "a threadsafe function finalizer is a raw N-API callback"
)]
unsafe extern "C" fn mark_gone(
    _env: napi_env,
    data: *mut std::ffi::c_void,
    _hint: *mut std::ffi::c_void,
) {
    // SAFETY: `data` is the `Arc` `settler` leaked for this function, and the
    // finalizer runs once.
    let gone = unsafe { Arc::from_raw(data.cast_const().cast::<Mutex<bool>>()) };
    *gone.lock().unwrap_or_else(PoisonError::into_inner) = true;
}

/// The callback, on the JS thread, with the outcome `send` boxed. A null
/// environment means the function is being torn down with the call queued:
/// the outcome is dropped and the promise left pending.
#[expect(
    unsafe_code,
    reason = "a threadsafe function callback is a raw N-API callback"
)]
unsafe extern "C" fn settle_on_js_thread<T: ToNapiValue>(
    env: napi_env,
    _js_callback: napi::sys::napi_value,
    context: *mut std::ffi::c_void,
    data: *mut std::ffi::c_void,
) {
    // SAFETY: `data` is the box `send` handed to its one accepted call.
    let outcome = unsafe { Box::from_raw(data.cast::<Result<T>>()) };
    if env.is_null() {
        return;
    }
    // SAFETY: a non-null `env` is this callback's live environment.
    let env = unsafe { Env::from_raw(env) };
    settle_deferred(&env, Deferred(context.cast()), *outcome);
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
