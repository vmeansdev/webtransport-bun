//! spawn_tracked: wrap tokio::spawn with task gauges (Phase 4.3.3).
//! Increments gauge on spawn, decrements on completion (success or panic).

use dashmap::DashMap;
use once_cell::sync::Lazy;
use std::sync::atomic::Ordering;
use std::sync::Arc;

use crate::panic_guard;
use crate::server_metrics::ServerMetrics;
use tokio::task::{AbortHandle, JoinHandle};

static TRACKED_TASK_IDS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
static OWNER_ABORTS: Lazy<DashMap<(u64, u64), AbortHandle>> = Lazy::new(DashMap::new);

pub(crate) fn release_empty_shards() {
    crate::native_memory::release_empty_shards(&OWNER_ABORTS);
}

/// Owners whose next finished task is held in its exit until it is aborted.
#[cfg(test)]
static STALL_NEXT_EXIT: std::sync::Mutex<std::collections::BTreeSet<u64>> =
    std::sync::Mutex::new(std::collections::BTreeSet::new());

#[derive(Clone, Copy)]
pub enum TaskKind {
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
pub fn spawn_tracked<F>(
    metrics: Arc<ServerMetrics>,
    owner_server_id: u64,
    kind: TaskKind,
    scope: panic_guard::PanicScope,
    fut: F,
) where
    F: std::future::Future<Output = ()> + Send + 'static,
{
    drop(spawn_with_watcher(
        metrics,
        owner_server_id,
        kind,
        scope,
        fut,
    ));
}

// The public path detaches this handle. Tests can join the same watcher
// because OWNER_ABORTS removal happens before panic dispatch.
pub(crate) fn spawn_with_watcher<F>(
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
    OWNER_ABORTS.insert((owner_server_id, task_id), handle.abort_handle());
    spawn_tracked_watcher(handle, owner_server_id, task_id, scope)
}

fn spawn_tracked_watcher(
    handle: JoinHandle<()>,
    owner_server_id: u64,
    task_id: u64,
    scope: panic_guard::PanicScope,
) -> JoinHandle<()> {
    tokio::task::spawn(async move {
        let result = handle.await;
        OWNER_ABORTS.remove(&(owner_server_id, task_id));
        if let Err(e) = result {
            if e.is_panic() {
                match scope {
                    panic_guard::PanicScope::Session(id) => {
                        crate::session_registry::abort_session(&id, 0, b"panic teardown");
                    }
                    panic_guard::PanicScope::Server(owner) => {
                        crate::session_registry::close_all_for_owner(owner, 0, b"panic teardown");
                    }
                    panic_guard::PanicScope::Conn(conn) => {
                        conn.close(wtransport::VarInt::from_u32(0), b"panic teardown");
                    }
                    panic_guard::PanicScope::LogOnly => {}
                }
                // Exception (A5, 4.9 sibling): read on the worker that contained the
                // panic, so it can race a JavaScript setenv. It runs only after a
                // contained panic, and memoizing it would change when the knob takes
                // effect. Expiry: when the addon snapshots its environment knobs on the
                // JavaScript thread at module load.
                if std::env::var("WEBTRANSPORT_VERBOSE_PANICS").ok().as_deref() == Some("1") {
                    crate::runtime_events::report_stderr!(
                        "webtransport-native: QUIC task panicked (contained): {:?}",
                        e
                    );
                } else {
                    crate::runtime_events::report_stderr!(
                        "webtransport-native: QUIC task panicked (contained)"
                    );
                }
            }
        }
    })
}

pub fn abort_server_tasks(server_id: u64) -> usize {
    let keys_and_handles: Vec<((u64, u64), AbortHandle)> = OWNER_ABORTS
        .iter()
        .filter(|entry| entry.key().0 == server_id)
        .map(|entry| (*entry.key(), entry.value().clone()))
        .collect();
    for (key, handle) in &keys_and_handles {
        OWNER_ABORTS.remove(key);
        handle.abort();
    }
    keys_and_handles.len()
}

pub fn server_task_count(server_id: u64) -> usize {
    OWNER_ABORTS
        .iter()
        .filter(|entry| entry.key().0 == server_id)
        .count()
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

#[cfg(test)]
#[path = "spawn_tracked_tests.rs"]
mod tests;
