//! The one engine of this process, behind every N-API entry point.

use crate::engine::{EngineRef, EngineState};
use std::sync::LazyLock;
use tokio::runtime::Handle;

static ENGINE: LazyLock<EngineRef> = LazyLock::new(EngineState::new);

pub(crate) fn engine() -> &'static EngineRef {
    &ENGINE
}

pub(crate) fn server_runtime() -> &'static Handle {
    engine().server_runtime()
}

pub(crate) fn client_runtime() -> &'static Handle {
    engine().client_runtime()
}
