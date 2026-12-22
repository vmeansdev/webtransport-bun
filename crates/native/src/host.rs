//! The one engine of this process, behind every N-API entry point.

use crate::engine::{EngineRef, EngineState};
use crate::session_registry::SessionRegistry;
use std::sync::LazyLock;
use tokio::runtime::Handle;

pub(crate) fn engine() -> &'static EngineRef {
    static ENGINE: LazyLock<EngineRef> = LazyLock::new(EngineState::new);
    &ENGINE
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
