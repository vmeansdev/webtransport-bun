//! Revoke sink producers and callbacks on their environment's JS thread.

use super::super::sink_open::Producer;
use super::pin::{SinkBufferRef, release_sink_buffer_ref};
use crate::env_teardown::EnvTeardown;
use crate::tsfn_slot::TsfnSlot;
use napi::threadsafe_function::{ErrorStrategy, ThreadsafeFunction, ThreadsafeFunctionCallMode};
use napi::{Env, Result};
use once_cell::sync::Lazy;
use std::sync::Arc;

type Callback = TsfnSlot<ThreadsafeFunction<usize, ErrorStrategy::Fatal>>;

struct Entry {
    producer: Arc<Producer>,
    callback: Arc<Callback>,
    pin: SinkBufferRef,
}

static OPEN: Lazy<EnvTeardown<usize, Entry>> = Lazy::new(Default::default);

#[expect(
    unsafe_code,
    reason = "the hook runs on the owning JS thread before the environment is freed"
)]
fn cleanup(key: usize) {
    // SAFETY: watch records the raw environment as its key, and invokes
    // this function only in that environment's synchronous cleanup hook.
    let env = unsafe { Env::from_raw(key as napi::sys::napi_env) };
    for (_, entry) in OPEN.release(key) {
        entry.callback.take_back();
        entry.producer.cancel();
        release_sink_buffer_ref(env, &entry.pin);
    }
}

pub(super) fn register(
    mut env: Env,
    producer: Arc<Producer>,
    pin: SinkBufferRef,
) -> Result<impl FnOnce() + Send + 'static> {
    let key = OPEN.watch(&mut env, cleanup)?;
    let id = Arc::as_ptr(&pin) as usize;
    let noop = env.create_function("wtSinkRelease", sink_release_noop)?;
    let mut tsfn: ThreadsafeFunction<usize, ErrorStrategy::Fatal> = noop
        .create_threadsafe_function(
            0,
            |ctx: napi::threadsafe_function::ThreadSafeCallContext<usize>| {
                if let Some(entry) = OPEN.forget(&ctx.value) {
                    release_sink_buffer_ref(ctx.env, &entry.pin);
                    entry.callback.release();
                }
                Ok(Vec::<napi::JsUnknown>::new())
            },
        )?;
    tsfn.unref(&env)?;
    let callback = Arc::new(TsfnSlot::new(tsfn));
    OPEN.note(
        id,
        key,
        Entry {
            producer,
            callback: Arc::clone(&callback),
            pin,
        },
    );
    // The slot and registry keep the last release on the JS thread. The
    // task sends no pointer or reference that a discarded call could retain.
    Ok(move || {
        let _ = callback.with(|tsfn| tsfn.call(id, ThreadsafeFunctionCallMode::NonBlocking));
    })
}

#[expect(
    unsafe_code,
    reason = "a threadsafe function needs a raw N-API target; it touches nothing"
)]
unsafe extern "C" fn sink_release_noop(
    _env: napi::sys::napi_env,
    _info: napi::sys::napi_callback_info,
) -> napi::sys::napi_value {
    std::ptr::null_mut()
}
