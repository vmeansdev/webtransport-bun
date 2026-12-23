//! What this process gives the library: its environment, its stderr and the
//! one engine behind every N-API entry point.

use crate::engine::{Engine, EngineRef};
use crate::process::{self, ProcessConfig};
use crate::session_registry::SessionRegistry;
use std::io::Write as _;
use std::sync::LazyLock;
use tokio::runtime::Handle;

/// Runs as the addon is loaded, before any export can be called.
#[napi::module_init]
fn configure_process() {
    let _ = process::configure(ProcessConfig {
        knob: Box::new(|name| std::env::var(name).ok()),
        report: Box::new(report),
    });
}

/// `eprintln!` that ignores a failed write. The host may have closed stderr,
/// and a report must not panic inside a panic handler or a session's teardown.
fn report(line: std::fmt::Arguments<'_>) {
    let _ = writeln!(std::io::stderr().lock(), "{line}");
}

pub(crate) fn engine() -> &'static EngineRef {
    static ENGINE: LazyLock<Engine> = LazyLock::new(Engine::new);
    ENGINE.state()
}

pub(crate) fn sessions() -> &'static SessionRegistry {
    &engine().sessions
}

pub(crate) fn server_runtime() -> &'static Handle {
    engine().server_runtime()
}

pub(crate) fn client_runtime() -> &'static Handle {
    engine().client_runtime()
}

#[cfg(test)]
#[path = "host_tests.rs"]
mod tests;
