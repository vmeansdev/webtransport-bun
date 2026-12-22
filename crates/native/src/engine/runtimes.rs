//! The two Tokio runtimes an engine owns.

use std::sync::{Mutex, OnceLock};
use tokio::runtime::{Handle, Runtime};

/// Default server worker count. Every measured alternative was worse (macOS:
/// 89k/s at two, 82k/s at four, 48k/s at ten), so two remains the default and
/// nothing derives it from `available_parallelism()`.
pub(crate) const DEFAULT_SERVER_WORKER_THREADS: usize = 2;

/// Parse `WEBTRANSPORT_NATIVE_SERVER_WORKERS`. Unset is the measured default;
/// a plain decimal integer in 1..=8 is honoured; everything else is an error
/// the caller reports once and replaces with the default.
pub(crate) fn parse_server_worker_threads(raw: Option<&str>) -> Result<usize, ()> {
    let Some(raw) = raw else {
        return Ok(DEFAULT_SERVER_WORKER_THREADS);
    };
    if raw.is_empty() || !raw.bytes().all(|b| b.is_ascii_digit()) {
        return Err(());
    }
    match raw.parse::<usize>() {
        Ok(n) if (1..=8).contains(&n) => Ok(n),
        _ => Err(()),
    }
}

/// Effective server worker count, resolved once per process.
pub(crate) fn server_worker_threads() -> usize {
    static RESOLVED: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *RESOLVED.get_or_init(|| {
        let raw = std::env::var("WEBTRANSPORT_NATIVE_SERVER_WORKERS").ok();
        match parse_server_worker_threads(raw.as_deref()) {
            Ok(n) => n,
            Err(()) => {
                crate::warn_invalid_knob(
                    &format!(
                        "WEBTRANSPORT_NATIVE_SERVER_WORKERS must be an integer 1..=8, got '{}'",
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
fn build_server_runtime() -> std::io::Result<Runtime> {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(server_worker_threads())
        .enable_all()
        .thread_name("wt-server")
        .build()
}

/// Drives client connections and their stream bridges, apart from the server
/// so a client and a server in one process cannot deadlock each other.
fn build_client_runtime() -> std::io::Result<Runtime> {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .enable_all()
        .thread_name("wt-client")
        .build()
}

/// One runtime, started on first use: a client-only process never runs the
/// server's threads.
pub(super) struct RuntimeSlot {
    build: fn() -> std::io::Result<Runtime>,
    name: &'static str,
    handle: OnceLock<Handle>,
    owned: Mutex<Option<Runtime>>,
}

impl RuntimeSlot {
    pub(super) fn server() -> Self {
        Self::new("server", build_server_runtime)
    }

    pub(super) fn client() -> Self {
        Self::new("client", build_client_runtime)
    }

    fn new(name: &'static str, build: fn() -> std::io::Result<Runtime>) -> Self {
        Self {
            build,
            name,
            handle: OnceLock::new(),
            owned: Mutex::new(None),
        }
    }

    pub(super) fn handle(&self) -> &Handle {
        self.handle.get_or_init(|| {
            let runtime = (self.build)().unwrap_or_else(|e| {
                crate::runtime_events::report_stderr!(
                    "webtransport-native: FATAL E_INTERNAL: failed to create {} Tokio runtime: {}",
                    self.name,
                    e
                );
                std::process::abort();
            });
            let handle = runtime.handle().clone();
            *self.owned.lock().unwrap_or_else(|e| e.into_inner()) = Some(runtime);
            handle
        })
    }
}

impl Drop for RuntimeSlot {
    /// The last reference may go on one of the runtime's own threads, where
    /// waiting for the runtime would panic.
    fn drop(&mut self) {
        let owned = self.owned.get_mut().unwrap_or_else(|e| e.into_inner());
        if let Some(runtime) = owned.take() {
            runtime.shutdown_background();
        }
    }
}
