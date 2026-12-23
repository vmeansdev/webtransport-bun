//! spawn_tracked: wrap tokio::spawn with task gauges (Phase 4.3.3).
//! Increments gauge on spawn, decrements on completion (success or panic).

use dashmap::DashMap;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use crate::engine::EngineRef;
use crate::panic_guard;
use crate::server_metrics::ServerMetrics;
use tokio::task::{AbortHandle, JoinHandle};

static TRACKED_TASK_IDS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

/// The abort handles of one engine's running tasks, by server and task id.
#[derive(Default)]
pub(crate) struct TrackedTasks {
    aborts: DashMap<(u64, u64), AbortHandle>,
}

/// Owners whose next finished task is held in its exit until it is aborted.
#[cfg(test)]
static STALL_NEXT_EXIT: std::sync::Mutex<std::collections::BTreeSet<u64>> =
    std::sync::Mutex::new(std::collections::BTreeSet::new());

#[derive(Clone, Copy)]
pub(crate) enum TaskKind {
    Session,
    Stream,
    /// The server's endpoint accept loop. Tracked and abortable like any other
    /// task, but counted apart from per-session work because it only exits on
    /// shutdown.
    Accept,
}

/// Spawn a future on the runtime with tracked gauges.
/// Decrements on completion (including panic path via spawn_quic_task_scoped).
/// `scope` bounds panic teardown to the owning session/server.
pub(crate) fn spawn_tracked<F>(
    engine: EngineRef,
    metrics: Arc<ServerMetrics>,
    owner_server_id: u64,
    kind: TaskKind,
    scope: panic_guard::PanicScope,
    fut: F,
) where
    F: std::future::Future<Output = ()> + Send + 'static,
{
    drop(spawn_with_watcher(
        engine,
        metrics,
        owner_server_id,
        kind,
        scope,
        fut,
    ));
}

// The public path detaches this handle. Tests can join the same watcher
// because its abort handle's removal happens before panic dispatch.
pub(crate) fn spawn_with_watcher<F>(
    engine: EngineRef,
    metrics: Arc<ServerMetrics>,
    owner_server_id: u64,
    kind: TaskKind,
    scope: panic_guard::PanicScope,
    fut: F,
) -> JoinHandle<()>
where
    F: std::future::Future<Output = ()> + Send + 'static,
{
    match kind {
        TaskKind::Session => {
            metrics.session_tasks_active.fetch_add(1, Ordering::Relaxed);
        }
        TaskKind::Stream => {
            metrics.stream_tasks_active.fetch_add(1, Ordering::Relaxed);
        }
        TaskKind::Accept => {
            metrics.accept_tasks_active.fetch_add(1, Ordering::Relaxed);
        }
    }
    let metrics_clone = Arc::clone(&metrics);
    let decrement = move || match kind {
        TaskKind::Session => {
            metrics_clone
                .session_tasks_active
                .fetch_sub(1, Ordering::Relaxed);
        }
        TaskKind::Stream => {
            metrics_clone
                .stream_tasks_active
                .fetch_sub(1, Ordering::Relaxed);
        }
        TaskKind::Accept => {
            metrics_clone
                .accept_tasks_active
                .fetch_sub(1, Ordering::Relaxed);
        }
    };
    let task_id = TRACKED_TASK_IDS.fetch_add(1, Ordering::Relaxed);
    let guard = DropGuard::new(decrement);
    let wrapped = async move {
        let _guard = guard;
        fut.await;
        #[cfg(test)]
        stall_exit_if_asked(owner_server_id).await;
    };
    let handle = tokio::task::spawn(wrapped);
    engine
        .tasks
        .aborts
        .insert((owner_server_id, task_id), handle.abort_handle());
    spawn_tracked_watcher(engine, handle, owner_server_id, task_id, scope)
}

fn spawn_tracked_watcher(
    engine: EngineRef,
    handle: JoinHandle<()>,
    owner_server_id: u64,
    task_id: u64,
    scope: panic_guard::PanicScope,
) -> JoinHandle<()> {
    tokio::task::spawn(async move {
        let result = handle.await;
        engine.tasks.aborts.remove(&(owner_server_id, task_id));
        if let Err(e) = result
            && e.is_panic()
        {
            panic_guard::report_contained_panic(scope, &e);
        }
    })
}

#[cfg(test)]
async fn stall_exit_if_asked(owner_server_id: u64) {
    let asked = STALL_NEXT_EXIT
        .lock()
        .expect("stall set")
        .remove(&owner_server_id);
    if asked {
        std::future::pending::<()>().await;
    }
}

struct DropGuard {
    f: Option<Box<dyn FnOnce() + Send>>,
}

impl DropGuard {
    fn new(f: impl FnOnce() + Send + 'static) -> Self {
        Self {
            f: Some(Box::new(f)),
        }
    }
}

impl Drop for DropGuard {
    fn drop(&mut self) {
        if let Some(f) = self.f.take() {
            f();
        }
    }
}

impl TrackedTasks {
    pub(crate) fn release_empty_shards(&self) {
        crate::engine::release_empty_shards(&self.aborts);
    }

    pub(crate) fn abort_server_tasks(&self, server_id: u64) -> usize {
        let keys_and_handles: Vec<((u64, u64), AbortHandle)> = self
            .aborts
            .iter()
            .filter(|entry| entry.key().0 == server_id)
            .map(|entry| (*entry.key(), entry.value().clone()))
            .collect();
        for (key, handle) in &keys_and_handles {
            self.aborts.remove(key);
            handle.abort();
        }
        keys_and_handles.len()
    }

    pub(crate) fn server_task_count(&self, server_id: u64) -> usize {
        self.aborts
            .iter()
            .filter(|entry| entry.key().0 == server_id)
            .count()
    }
}

#[cfg(test)]
#[path = "spawn_tracked_tests.rs"]
mod tests;
