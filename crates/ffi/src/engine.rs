//! `wt_engine`: what owns the threads and everything opened on them.

use crate::config::wt_engine_config;
use crate::fault::{Fault, WT_E_INTERNAL, wt_error};
use crate::handles;
use crate::log::LogLine;
use crate::queue::{Gift, Queue, submit, wt_cq, wt_op};
use crate::raw::{Out, export, required};
use crate::ring::Ending;
use parking_lot::Mutex;
use std::sync::{Arc, Weak};
use std::time::Duration;
use tokio::runtime::{Handle, Runtime};
use webtransport_core::engine::Engine;

/// The threads servers and clients run on, and the state they share.
pub type wt_engine = u64;

/// The one thread pending operations are polled on. The queues keep it, so
/// that an operation outlives the engine it was submitted to.
pub(crate) struct OpsRuntime(Option<Runtime>);

impl OpsRuntime {
    fn start() -> Result<Self, Fault> {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .max_blocking_threads(4)
            .thread_name("wt-ops")
            .enable_time()
            .build()
            .map(|runtime| Self(Some(runtime)))
            .map_err(|e| Fault::new(WT_E_INTERNAL, format!("no thread for operations: {e}")))
    }

    #[expect(clippy::expect_used, reason = "only drop takes the runtime")]
    pub(crate) fn handle(&self) -> &Handle {
        self.0.as_ref().expect("a runtime until dropped").handle()
    }
}

impl Drop for OpsRuntime {
    /// The last owner may be an operation on this very thread, where waiting
    /// for the runtime would never end.
    fn drop(&mut self) {
        if let Some(runtime) = self.0.take() {
            runtime.shutdown_background();
        }
    }
}

pub(crate) struct EngineObject {
    pub(crate) core: Engine,
    pub(crate) ops: Arc<OpsRuntime>,
    pub(crate) log: LogLine,
    /// `None` once the engine stopped.
    queues: Mutex<Option<Vec<Weak<Queue>>>>,
}

impl EngineObject {
    /// Remembers a queue, whose operations end with the engine.
    pub(crate) fn note(&self, queue: &Arc<Queue>) -> Result<(), Fault> {
        let mut queues = self.queues.lock();
        let stopped = || Fault::new(crate::fault::WT_E_SESSION_CLOSED, "the engine is shut down");
        let queues = queues.as_mut().ok_or_else(stopped)?;
        queues.retain(|queue| queue.strong_count() > 0);
        queues.push(Arc::downgrade(queue));
        Ok(())
    }

    /// Completes what is pending on every queue, but for `except`.
    fn stopped(&self, except: Option<(&Arc<Queue>, wt_op)>) {
        let queues = self.queues.lock().take().unwrap_or_default();
        for queue in queues.iter().filter_map(Weak::upgrade) {
            let spared = except
                .filter(|(own, _)| Arc::ptr_eq(own, &queue))
                .map(|(_, op)| op);
            queue.ring.end(Ending::EngineStopped, spared);
        }
    }
}

impl Drop for EngineObject {
    fn drop(&mut self) {
        self.stopped(None);
    }
}

export! {
    /// Makes an engine. Its threads start with the first server or client. A
    /// process seldom needs more than one. `config` may be null for the
    /// defaults.
    fn wt_engine_new(config: *const wt_engine_config, out: Out<'_, wt_engine>, error: Out<'_, wt_error>) {
        crate::fault::explained(error, || {
            let out = required(out)?;
            // SAFETY: the header's contract for `config`.
            let config = unsafe { wt_engine_config::read(config) }?;
            crate::experimental::process::install();
            let engine = EngineObject {
                core: Engine::with_config(config)?,
                ops: Arc::new(OpsRuntime::start()?),
                log: LogLine::new(),
                queues: Mutex::new(Some(Vec::new())),
            };
            out.write(handles::insert(Arc::new(engine)));
            Ok(())
        })
    }

    /// Closes every server and session of the engine, waits for them for up
    /// to `grace_ms`, and stops its threads. Cancelling the operation does not
    /// stop the shutdown. It completes with
    /// `WT_E_BACKPRESSURE_TIMEOUT` if that cut something short. Everything
    /// else pending on the engine's queues completes before it does, and the
    /// queues take no more operations.
    fn wt_engine_shutdown(engine: wt_engine, queue: wt_cq, grace_ms: u32, user_data: u64, op: Out<'_, wt_op>) {
        let engine = handles::get::<EngineObject>(engine)?;
        let own = handles::get::<Queue>(queue)?;
        submit(queue, user_data, op, |id| {
            // On a task of its own: ending the other operations takes their
            // locks, and an operation is polled under its own.
            let task = tokio::spawn(async move {
                let grace = Duration::from_millis(grace_ms.into());
                let done = engine.core.shutdown(grace).await;
                engine.stopped(Some((&own, id)));
                done
            });
            Ok(async move {
                match task.await {
                    Ok(done) => done.map(|()| Gift::None).into(),
                    Err(lost) => Fault::new(WT_E_INTERNAL, lost.to_string()).into(),
                }
            })
        })
    }

    /// Releases the engine. One that was not shut down stops where it stands,
    /// and peers find out by timeout. 0 is fine.
    fn wt_engine_release(engine: wt_engine) {
        handles::release::<EngineObject>(engine)
    }
}

#[cfg(test)]
#[path = "engine_tests.rs"]
mod tests;
