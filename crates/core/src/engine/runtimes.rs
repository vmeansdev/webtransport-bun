//! The two Tokio runtimes an engine owns.

use crate::error::{WtCode, WtError, WtResult};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use tokio::runtime::{Handle, Runtime};

/// Default server worker count. More was slower on macOS (89k/s at two, 82k/s
/// at four, 48k/s at ten) and on Linux paid off only once sixteen busy
/// JavaScript threads saturated two, so nothing derives it from
/// `available_parallelism()`.
pub(crate) const DEFAULT_SERVER_WORKER_THREADS: usize = 2;

/// The counts a host may ask for, in the environment or for one engine. The
/// upper bound only catches slips: what helps depends on the machine.
pub(crate) fn is_server_worker_count(n: usize) -> bool {
    (1..=1024).contains(&n)
}

/// Parse `WEBTRANSPORT_NATIVE_SERVER_WORKERS`, a supported setting. Unset is the measured default;
/// a plain decimal integer in 1..=1024 is honoured; everything else is an error
/// the caller reports once and replaces with the default.
pub(crate) fn parse_server_worker_threads(raw: Option<&str>) -> Result<usize, ()> {
    let Some(raw) = raw else {
        return Ok(DEFAULT_SERVER_WORKER_THREADS);
    };
    if raw.is_empty() || !raw.bytes().all(|b| b.is_ascii_digit()) {
        return Err(());
    }
    match raw.parse::<usize>() {
        Ok(n) if is_server_worker_count(n) => Ok(n),
        _ => Err(()),
    }
}

/// Server worker count of an engine that names none, resolved once per process.
pub fn server_worker_threads() -> usize {
    static RESOLVED: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *RESOLVED.get_or_init(|| {
        let raw = crate::process::knob("WEBTRANSPORT_NATIVE_SERVER_WORKERS");
        match parse_server_worker_threads(raw.as_deref()) {
            Ok(n) => n,
            Err(()) => {
                crate::process::warn_invalid_knob(
                    &format!(
                        "WEBTRANSPORT_NATIVE_SERVER_WORKERS must be an integer 1..=1024, got '{}'",
                        raw.unwrap_or_default()
                    ),
                    "2",
                );
                DEFAULT_SERVER_WORKER_THREADS
            }
        }
    })
}

/// Drives the server: accept loops, server sessions and their stream bridges.
/// `scripts/check-doc-truth.ts` pins the default and the resolver.
fn build_server_runtime(threads: Option<usize>, running: &Running) -> std::io::Result<Runtime> {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(threads.unwrap_or_else(server_worker_threads))
        .enable_all()
        .thread_name("wt-server")
        .on_thread_start(running.count_start())
        .on_thread_stop(running.count_stop())
        .build()
}

/// Drives client connections and their stream bridges, apart from the server
/// so a client and a server in one process cannot deadlock each other.
fn build_client_runtime(_: Option<usize>, running: &Running) -> std::io::Result<Runtime> {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .enable_all()
        .thread_name("wt-client")
        .on_thread_start(running.count_start())
        .on_thread_stop(running.count_stop())
        .build()
}

/// How many threads of a runtime have started and not ended.
#[derive(Default)]
struct Running(Arc<AtomicUsize>);

impl Running {
    fn count_start(&self) -> impl Fn() + Send + Sync + 'static {
        let count = Arc::clone(&self.0);
        move || {
            count.fetch_add(1, Ordering::AcqRel);
        }
    }

    fn count_stop(&self) -> impl Fn() + Send + Sync + 'static {
        let count = Arc::clone(&self.0);
        move || {
            count.fetch_sub(1, Ordering::AcqRel);
        }
    }
}

type Build = fn(Option<usize>, &Running) -> std::io::Result<Runtime>;

/// One runtime, started on first use: a client-only process never runs the
/// server's threads.
pub(super) struct RuntimeSlot {
    build: Build,
    /// The worker count the engine was made with, if it named one.
    threads: Option<usize>,
    name: &'static str,
    handle: OnceLock<Handle>,
    owned: Mutex<Option<Runtime>>,
    running: Running,
}

impl RuntimeSlot {
    pub(super) fn server(threads: Option<usize>) -> Self {
        Self::new("server", build_server_runtime, threads)
    }

    pub(super) fn client() -> Self {
        Self::new("client", build_client_runtime, None)
    }

    fn new(name: &'static str, build: Build, threads: Option<usize>) -> Self {
        Self {
            build,
            threads,
            name,
            handle: OnceLock::new(),
            owned: Mutex::new(None),
            running: Running::default(),
        }
    }

    /// Starts the runtime unless it already runs.
    pub(super) fn start(&self) -> WtResult<&Handle> {
        // Held while building, so two first users share one runtime.
        let mut owned = self.owned.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(handle) = self.handle.get() {
            return Ok(handle);
        }
        let runtime = (self.build)(self.threads, &self.running).map_err(|e| {
            let detail = format!("failed to start the {} runtime: {e}", self.name);
            WtError::new(WtCode::EInternal, detail)
        })?;
        let handle = self.handle.get_or_init(|| runtime.handle().clone());
        *owned = Some(runtime);
        Ok(handle)
    }

    /// Gives up the runtime, if it was started. Tasks keep running until the
    /// caller drops or stops it.
    pub(super) fn take(&self) -> Option<Runtime> {
        let mut owned = self.owned.lock().unwrap_or_else(|e| e.into_inner());
        owned.take()
    }

    /// Whether a runtime told to stop is done: every task dropped and every
    /// thread ended. The task count alone falls before the task is dropped, but
    /// the thread that drops it still runs.
    pub(super) fn has_ended(&self) -> bool {
        let tasks = self.handle.get().map(|h| h.metrics().num_alive_tasks());
        tasks.unwrap_or(0) == 0 && self.running.0.load(Ordering::Acquire) == 0
    }

    /// The runtime, started on first use. Panics if it cannot start; an entry
    /// point that can refuse calls [`Self::start`] first.
    #[expect(
        clippy::panic,
        reason = "servers and connects start their runtime first and refuse when it cannot run"
    )]
    pub(super) fn handle(&self) -> &Handle {
        if let Some(handle) = self.handle.get() {
            return handle;
        }
        self.start().unwrap_or_else(|error| panic!("{error}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_runtime_that_cannot_start_is_refused_and_can_be_tried_again() {
        static STARTS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let slot = RuntimeSlot::new(
            "probe",
            |threads, running| match STARTS.fetch_add(1, std::sync::atomic::Ordering::Relaxed) {
                0 => Err(std::io::Error::other("no threads left")),
                _ => build_client_runtime(threads, running),
            },
            None,
        );
        assert_eq!(
            slot.start().unwrap_err().to_string(),
            "E_INTERNAL: failed to start the probe runtime: no threads left"
        );
        let (first, second) = std::thread::scope(|scope| {
            let start = || slot.start().unwrap().id();
            let other = scope.spawn(start);
            (start(), other.join().unwrap())
        });
        assert_eq!(first, second, "two first users share one runtime");
        assert_eq!(STARTS.load(std::sync::atomic::Ordering::Relaxed), 2);
    }
}
