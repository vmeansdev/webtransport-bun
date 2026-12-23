//! `wt_cq`: completion queues, and how every other module submits to one.

use crate::buffer::wt_buf;
use crate::engine::{EngineObject, OpsRuntime, wt_engine};
use crate::fault::{
    Fault, WT_E_CANCELLED, WT_E_INTERNAL, WT_E_QUEUE_CLOSED, WT_E_QUEUE_FULL, WT_E_SESSION_CLOSED,
    wt_error, wt_status,
};
use crate::handles::{self, Object};
use crate::raw::{Out, export, required};
use crate::ring::{Ending, Finished, MOST_AT_ONCE, Refused, Reservation, Ring, Wake};
use std::ffi::c_void;
use std::future::Future;
use std::sync::Arc;
use webtransport_core::panic_guard::catch_task_panic;

/// A completion queue.
pub type wt_cq = u64;
/// One submitted operation. It is a value: there is nothing to release, and
/// using one that is over does nothing.
pub type wt_op = u64;

/// Runs when a queue stops being empty, on any thread, also inside a submit.
/// It must return soon, must not call this library, and must not take a lock
/// that is held around a submit.
pub type wt_wake_fn = Option<unsafe extern "C" fn(context: *mut c_void)>;

/// Nothing but the status.
pub const WT_RESULT_NONE: u32 = 0;
/// `handle` is a new object the caller releases.
pub const WT_RESULT_HANDLE: u32 = 1;
/// `buf` is a buffer the caller releases.
pub const WT_RESULT_BUFFER: u32 = 2;
/// The peer finished, or the session or server is over: nothing more comes.
pub const WT_RESULT_END: u32 = 3;
/// `error.session_code`, if its flag is set, and `buf`, the reason, are what
/// the session closed with. The status is `WT_OK`.
pub const WT_RESULT_CLOSED: u32 = 4;

/// One operation that is over.
#[repr(C)]
pub struct wt_completion {
    pub op: wt_op,
    /// What the submit was given.
    pub user_data: u64,
    /// The new object of `WT_RESULT_HANDLE`, else 0.
    pub handle: u64,
    /// The buffer of `WT_RESULT_BUFFER` and `WT_RESULT_CLOSED`, else null.
    pub buf: Option<Box<wt_buf>>,
    /// How many datagrams a send took, also when it failed later.
    pub count: u64,
    /// A `WT_RESULT_` value.
    pub kind: u32,
    pub reserved: u32,
    /// Its `code` is the operation's status.
    pub error: wt_error,
}

/// What an operation gives. Uncollected, it owns what it carries.
pub(crate) enum Gift {
    None,
    Object(Object),
    Buffer(Box<wt_buf>),
    End,
    Closed {
        code: Option<u32>,
        reason: Box<wt_buf>,
    },
}

pub(crate) struct Outcome {
    pub(crate) gift: Gift,
    pub(crate) count: u64,
    pub(crate) fault: Option<Box<Fault>>,
}

impl From<Gift> for Outcome {
    fn from(gift: Gift) -> Self {
        Self {
            gift,
            count: 0,
            fault: None,
        }
    }
}

impl From<Fault> for Outcome {
    fn from(fault: Fault) -> Self {
        Self {
            fault: Some(Box::new(fault)),
            ..Gift::None.into()
        }
    }
}

impl<T: Into<Outcome>, E: Into<Fault>> From<Result<T, E>> for Outcome {
    fn from(result: Result<T, E>) -> Self {
        result.map_or_else(|error| error.into().into(), Into::into)
    }
}

fn ending(ending: Ending) -> Fault {
    match ending {
        Ending::Cancelled | Ending::QueueClosed => Fault::bare(WT_E_CANCELLED),
        Ending::EngineStopped => Fault::new(WT_E_SESSION_CLOSED, "the engine is shut down"),
    }
}

fn fill(done: Finished<Outcome>) -> wt_completion {
    let Outcome { gift, count, fault } = done.value;
    let mut completion = wt_completion {
        op: done.op,
        user_data: done.user,
        handle: 0,
        buf: None,
        count,
        kind: WT_RESULT_NONE,
        reserved: 0,
        error: fault.map_or(wt_error::NONE, |fault| fault.to_c()),
    };
    match gift {
        Gift::None => {}
        Gift::End => completion.kind = WT_RESULT_END,
        Gift::Object(object) => {
            completion.kind = WT_RESULT_HANDLE;
            completion.handle = handles::insert(object);
        }
        Gift::Buffer(buf) => {
            completion.kind = WT_RESULT_BUFFER;
            completion.buf = Some(buf);
        }
        Gift::Closed { code, reason } => {
            completion.kind = WT_RESULT_CLOSED;
            completion.buf = Some(reason);
            if let Some(code) = code {
                completion.error.flags |= crate::fault::WT_ERROR_HAS_SESSION_CODE;
                completion.error.session_code = code;
            }
        }
    }
    completion
}

pub(crate) struct Queue {
    pub(crate) ring: Arc<Ring<Outcome>>,
    /// Keeps the thread its operations finish on.
    ops: Arc<OpsRuntime>,
}

impl Drop for Queue {
    fn drop(&mut self) {
        self.close();
    }
}

impl Queue {
    fn close(&self) {
        self.ring.end(Ending::QueueClosed, None);
        self.ring.silence();
    }

    fn reserve(&self) -> Result<Reservation<Outcome>, Fault> {
        self.ring.reserve().map_err(|refused| match refused {
            Refused::Full => Fault::new(WT_E_QUEUE_FULL, "the completion queue is full"),
            Refused::Ended(Ending::EngineStopped) => ending(Ending::EngineStopped),
            Refused::Ended(_) => Fault::bare(WT_E_QUEUE_CLOSED),
        })
    }
}

/// Submits what `begin` gives. The slot is taken first, so a refused submit
/// has no effect. `op` is written before the operation can complete.
pub(crate) fn submit<F>(
    queue: wt_cq,
    user: u64,
    op: Out<'_, wt_op>,
    begin: impl FnOnce(wt_op) -> Result<F, Fault>,
) -> Result<(), Fault>
where
    F: Future<Output = Outcome> + Send + 'static,
{
    let queue = handles::get::<Queue>(queue)?;
    let place = queue.reserve()?;
    let id = place.op();
    // Calls into the core start tasks and timers of their own.
    let _runtime = queue.ops.handle().enter();
    let task = begin(id)?;
    if let Some(op) = op {
        op.write(id);
    }
    let task = async move {
        let done = catch_task_panic("operation", task).await;
        done.unwrap_or_else(|| Fault::bare(WT_E_INTERNAL).into())
    };
    if let Some(driver) = place.start(user, task) {
        queue.ops.handle().spawn(driver);
    }
    Ok(())
}

/// The caller's pointer for its wake function, which that function promises to
/// take on any thread.
struct Context(*mut c_void);
// SAFETY: only ever handed back to the caller's own function.
unsafe impl Send for Context {}
// SAFETY: as above.
unsafe impl Sync for Context {}

fn wake(function: wt_wake_fn, context: *mut c_void) -> Option<Wake> {
    let function = function?;
    let context = Context(context);
    Some(Box::new(move || {
        let context: &Context = &context;
        // SAFETY: the caller vouches for the function and its context until
        // the queue is closed or released.
        unsafe { function(context.0) }
    }))
}

const MOST_OPERATIONS: u32 = 1 << 20;

export! {
    /// Makes a queue for up to `capacity` operations, from 1 to 1048576, that
    /// are pending or not yet collected. `wake_fn` may be null.
    fn wt_cq_new(engine: wt_engine, capacity: u32, wake_fn: wt_wake_fn, wake_context: *mut c_void, out: Out<'_, wt_cq>) {
        let engine = handles::get::<EngineObject>(engine)?;
        let out = required(out)?;
        if !(1..=MOST_OPERATIONS).contains(&capacity) {
            return Err(Fault::invalid("capacity must be from 1 to 1048576"));
        }
        let failed: fn(Ending) -> Outcome = |why| ending(why).into();
        let queue = Arc::new(Queue {
            ring: Ring::new(capacity, failed, wake(wake_fn, wake_context)),
            ops: Arc::clone(&engine.ops),
        });
        engine.note(&queue)?;
        out.write(handles::insert(queue));
        Ok(())
    }

    /// Waits for completions and writes up to `max` of them, at most 64, to
    /// `out`. `timeout_ms` is how long to wait for the first: 0 not at all, a
    /// negative number without end. Gives their number, 0 after the timeout,
    /// or a negative status: `-WT_E_QUEUE_CLOSED` once the queue is closed and
    /// empty. `completion_size` is `sizeof(wt_completion)`.
    fn wt_cq_wait(queue: wt_cq, out: *mut wt_completion, completion_size: usize, max: u32, timeout_ms: i32) -> i32 {
        wait(queue, out, completion_size, max, timeout_ms).unwrap_or_else(|status: wt_status| -status)
    }

    /// Cancels an operation. It still completes, once: with `WT_E_CANCELLED`
    /// or, if it was over already, with its own result.
    fn wt_op_cancel(queue: wt_cq, op: wt_op) {
        handles::get::<Queue>(queue)?.ring.cancel(op);
        Ok(())
    }

    /// Refuses new operations and cancels the pending ones. Their completions
    /// can still be collected. The wake function is not called again once
    /// this returns.
    fn wt_cq_close(queue: wt_cq) {
        handles::get::<Queue>(queue)?.close();
        Ok(())
    }

    /// Closes the queue and drops what was not collected, with the objects and
    /// buffers it carries. 0 is fine.
    fn wt_cq_release(queue: wt_cq) {
        if queue != 0 {
            handles::take::<Queue>(queue)?.close();
        }
        Ok(())
    }
}

fn wait(
    queue: wt_cq,
    out: *mut wt_completion,
    size: usize,
    max: u32,
    timeout_ms: i32,
) -> Result<i32, wt_status> {
    let invalid = crate::fault::WT_E_INVALID_ARGUMENT;
    if out.is_null() || !out.is_aligned() || max == 0 || size != size_of::<wt_completion>() {
        return Err(invalid);
    }
    let queue = handles::get::<Queue>(queue).map_err(|fault| fault.status)?;
    let max = (max as usize).min(MOST_AT_ONCE);
    let mut at = 0;
    let ring = &queue.ring;
    let count = ring.wait(max, timeout_ms, |done| {
        // SAFETY: the caller has room for `max` completions, and the queue
        // hands over no more than that.
        let to = unsafe { out.add(at) };
        // SAFETY: as above; what was there before is the caller's.
        unsafe { to.write(fill(done)) };
        at += 1;
    });
    count.map(|n| n as i32).ok_or(WT_E_QUEUE_CLOSED)
}
