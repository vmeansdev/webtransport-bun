//! Panic containment: wrap Rust entrypoints so wtransport/quinn panics
//! never take down the Bun process. Translate to E_INTERNAL + log.

use crate::engine::EngineRef;
use crate::error::{WtError, WtResult};
use std::panic::{self, AssertUnwindSafe};
use std::sync::atomic::{AtomicBool, Ordering};

const E_INTERNAL_PREFIX: &str = "E_INTERNAL: ";
static PANIC_LOG_VERBOSE: AtomicBool = AtomicBool::new(false);

pub fn set_panic_log_verbose(enabled: bool) {
    PANIC_LOG_VERBOSE.store(enabled, Ordering::Relaxed);
}

/// Places where a test can make one server, or one stream bridge, panic.
#[cfg(test)]
pub(crate) static PANIC_POINTS: std::sync::Mutex<Vec<(u64, &'static str)>> =
    std::sync::Mutex::new(Vec::new());

/// Panics once if a test armed `(owner, stage)`; nothing outside tests. The
/// owner is a server id, or the address of a bridge's shared state.
#[inline]
pub(crate) fn panic_point(_owner: u64, _stage: &'static str) {
    #[cfg(test)]
    {
        let mut points = PANIC_POINTS.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(at) = points.iter().position(|p| *p == (_owner, _stage)) {
            points.remove(at);
            drop(points);
            panic!("panic point {_stage}");
        }
    }
}

/// What a test names to arm a [`panic_point`]: the address of state the task
/// shares with it.
pub(crate) fn panic_owner<T>(shared: &T) -> u64 {
    std::ptr::from_ref(shared).addr() as u64
}

/// Drives `task`; a panic in it is reported and gives `None` instead of ending
/// the caller, which still has to settle what the task left open.
pub(crate) async fn catch_task_panic<T>(
    what: &str,
    task: impl std::future::Future<Output = T>,
) -> Option<T> {
    use std::task::Poll;
    let mut task = std::pin::pin!(task);
    let outcome = std::future::poll_fn(|cx| {
        match panic::catch_unwind(AssertUnwindSafe(|| task.as_mut().poll(cx))) {
            Ok(polled) => polled.map(Some),
            Err(_) => Poll::Ready(None),
        }
    })
    .await;
    if outcome.is_none() {
        crate::runtime_events::report_stderr!(
            "webtransport-native: {what} task panicked (contained)"
        );
    }
    outcome
}

/// Poisons `lock` the way a panic under its guard does.
#[cfg(test)]
pub(crate) fn poison<T>(lock: &std::sync::Mutex<T>) {
    let hold = std::panic::AssertUnwindSafe(|| {
        let _guard = lock.lock();
        panic!("poison probe");
    });
    let _ = std::panic::catch_unwind(hold);
    assert!(lock.is_poisoned());
}

/// Run a closure, catching panics and converting to `Err(E_INTERNAL: ...)`.
/// Logs the panic for debugging.
pub fn catch_panic<R, F>(f: F) -> WtResult<R>
where
    F: FnOnce() -> WtResult<R> + std::panic::UnwindSafe,
{
    match panic::catch_unwind(AssertUnwindSafe(f)) {
        Ok(inner) => inner,
        Err(panic_any) => {
            let msg = panic_any
                .downcast_ref::<&str>()
                .map(|s| (*s).to_string())
                .or_else(|| panic_any.downcast_ref::<String>().cloned())
                .unwrap_or_else(|| "panic (no message)".to_string());
            let verbose = PANIC_LOG_VERBOSE.load(Ordering::Relaxed);
            if verbose {
                crate::runtime_events::report_stderr!(
                    "webtransport-native: panic contained: {}",
                    msg
                );
            } else {
                crate::runtime_events::report_stderr!("webtransport-native: panic contained");
            }
            let out_msg = if verbose {
                msg
            } else {
                "panic (redacted)".to_string()
            };
            Err(WtError::exact(format!("{}{}", E_INTERNAL_PREFIX, out_msg)))
        }
    }
}

/// Teardown scope applied when a QUIC task panics. Keeps the blast radius
/// proportional to what the task could have corrupted: never the whole process.
pub enum PanicScope {
    /// Close a single server-side session (stream/session-scoped tasks).
    Session {
        engine: EngineRef,
        id: std::sync::Arc<str>,
    },
    /// Close every session owned by one server instance (accept-loop tasks).
    Server { engine: EngineRef, owner: u64 },
    /// Close a specific connection (client-side tasks).
    Conn(wtransport::Connection),
    /// Nothing to tear down beyond the task itself; log only.
    LogOnly,
}

#[cfg(test)]
impl PanicScope {
    pub(crate) fn server_for_tests(owner: u64) -> Self {
        Self::Server {
            engine: std::sync::Arc::clone(crate::engine::for_tests()),
            owner,
        }
    }

    pub(crate) fn session_for_tests(id: &str) -> Self {
        Self::Session {
            engine: std::sync::Arc::clone(crate::engine::for_tests()),
            id: id.into(),
        }
    }
}

/// Spawn a Tokio task that touches QUIC. Panics in the task are contained:
/// the runtime continues; a watcher logs and tears down only the given scope.
/// Use this instead of `Runtime::spawn` for any task that drives wtransport/quinn.
pub fn spawn_quic_task_scoped<F>(scope: PanicScope, fut: F)
where
    F: std::future::Future<Output = ()> + Send + 'static,
{
    let handle = tokio::task::spawn(fut);
    tokio::task::spawn(async move {
        if let Err(e) = handle.await
            && e.is_panic()
        {
            report_contained_panic(scope, &e);
        }
    });
}

/// Tear down what a panicked QUIC task could have corrupted, then report the
/// panic: its payload when the server's `debug` option or
/// `WEBTRANSPORT_VERBOSE_PANICS=1` asks for it, else a one-line notice.
pub(crate) fn report_contained_panic(scope: PanicScope, error: &tokio::task::JoinError) {
    match scope {
        PanicScope::Session { engine, id } => {
            engine.sessions.abort_session(&id, 0, b"panic teardown");
        }
        PanicScope::Server { engine, owner } => {
            engine
                .sessions
                .close_all_for_owner(owner, 0, b"panic teardown");
        }
        PanicScope::Conn(conn) => {
            conn.close(wtransport::VarInt::from_u32(0), b"panic teardown");
        }
        PanicScope::LogOnly => {}
    }
    if panic_payload_wanted() {
        crate::runtime_events::report_stderr!(
            "webtransport-native: QUIC task panicked (contained): {:?}",
            error
        );
    } else {
        crate::runtime_events::report_stderr!(
            "webtransport-native: QUIC task panicked (contained)"
        );
    }
}

fn panic_payload_wanted() -> bool {
    // Exception (A5, 4.9 sibling): read on the worker that contained the
    // panic, so it can race a JavaScript setenv. It runs only after a
    // contained panic, and memoizing it would change when the knob takes
    // effect. Expiry: when the addon snapshots its environment knobs on the
    // JavaScript thread at module load.
    PANIC_LOG_VERBOSE.load(Ordering::Relaxed)
        || std::env::var("WEBTRANSPORT_VERBOSE_PANICS").ok().as_deref() == Some("1")
}

/// Legacy unscoped spawn: log-only containment. Prefer `spawn_quic_task_scoped`.
pub fn spawn_quic_task<F>(fut: F)
where
    F: std::future::Future<Output = ()> + Send + 'static,
{
    spawn_quic_task_scoped(PanicScope::LogOnly, fut);
}

#[test]
fn panic_guard_reports_sync_and_task_failures_with_opt_in_detail() {
    if let Ok(mode) = std::env::var("WT_TEST_DIAGNOSTIC_CHILD") {
        let verbose = mode == "1";
        set_panic_log_verbose(verbose);
        // Observe only our containment reports, not the default Rust panic hook.
        std::panic::set_hook(Box::new(|_| {}));
        let err = catch_panic::<(), _>(|| panic!("sync-probe")).unwrap_err();
        assert_eq!(
            err.to_string(),
            if verbose {
                "E_INTERNAL: sync-probe"
            } else {
                "E_INTERNAL: panic (redacted)"
            }
        );
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .start_paused(true)
            .build()
            .unwrap();
        rt.block_on(async {
            spawn_quic_task_scoped(PanicScope::LogOnly, async { panic!("task-probe") });
            // Paused time advances only once the runnable child and watcher are idle.
            tokio::time::sleep(std::time::Duration::from_millis(1)).await;
        });
        return;
    }
    for verbose in [false, true] {
        let stderr = crate::lib_tests::diagnostic_child(verbose);
        let lines: Vec<_> = stderr
            .lines()
            .filter(|s| s.starts_with("webtransport-native: "))
            .collect();
        assert_eq!(lines.len(), 2, "{stderr}");
        assert_eq!(
            lines[0],
            if verbose {
                "webtransport-native: panic contained: sync-probe"
            } else {
                "webtransport-native: panic contained"
            }
        );
        assert!(lines[1].starts_with("webtransport-native: QUIC task panicked (contained)"));
        assert_eq!(lines[1].contains("task-probe"), verbose);
    }
}
