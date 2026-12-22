//! What one user of the library owns: the runtimes its servers and clients
//! run on, and the state they share.

mod runtimes;

use runtimes::RuntimeSlot;
use std::sync::Arc;
use tokio::runtime::Handle;

pub(crate) use runtimes::server_worker_threads;
#[cfg(test)]
pub(crate) use runtimes::{DEFAULT_SERVER_WORKER_THREADS, parse_server_worker_threads};

/// A reference to an engine, held by everything that runs on it.
pub type EngineRef = Arc<EngineState>;

pub struct EngineState {
    server: RuntimeSlot,
    client: RuntimeSlot,
}

impl EngineState {
    pub fn new() -> EngineRef {
        Arc::new(Self {
            server: RuntimeSlot::server(),
            client: RuntimeSlot::client(),
        })
    }

    pub fn server_runtime(&self) -> &Handle {
        self.server.handle()
    }

    pub fn client_runtime(&self) -> &Handle {
        self.client.handle()
    }
}

/// The engine the core's own tests share.
#[cfg(test)]
pub(crate) fn for_tests() -> &'static EngineRef {
    static ENGINE: std::sync::LazyLock<EngineRef> = std::sync::LazyLock::new(EngineState::new);
    &ENGINE
}
