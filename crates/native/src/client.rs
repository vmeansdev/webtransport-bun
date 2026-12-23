//! N-API client sessions over the core's.

mod connect_napi;
mod env_teardown;
mod registry;
mod session_handle;
mod session_ops;

pub use connect_napi::{connect, flush_client_closes, take_client_session};
pub use session_handle::ClientSessionHandle;

use registry::{
    CLIENT_HANDLE_REGISTRY, ConnectResult, connect_outcome, deliver_session_closed,
    handle_connect_callback_status, insert_registry_entry, remove_client_registry_entry,
    report_client_registry_recovery,
};
pub(crate) use webtransport_core::client::*;
