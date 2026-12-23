//! Client sessions waiting for JavaScript to take them, and their close callback.

use super::{ClientSession, ClientSessionClosed};
use crate::tsfn_slot::TsfnSlot;
use napi::threadsafe_function::{ErrorStrategy, ThreadsafeFunction, ThreadsafeFunctionCallMode};
use once_cell::sync::Lazy;
use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

pub(super) static CLIENT_HANDLE_REGISTRY: Lazy<Mutex<HashMap<String, ClientSession>>> =
    Lazy::new(|| Mutex::new(HashMap::new()));
pub(super) enum ConnectResult {
    Ok(String),
    Err(crate::error::WtError),
}

pub(super) struct RegistryMutation<T> {
    pub(super) value: T,
    pub(super) poison_recovered: bool,
}

pub(super) fn remove_registry_entry(
    registry: &Mutex<HashMap<String, ClientSession>>,
    handle_id: &str,
) -> RegistryMutation<Option<ClientSession>> {
    match registry.lock() {
        Ok(mut guard) => RegistryMutation {
            value: guard.remove(handle_id),
            poison_recovered: false,
        },
        Err(poisoned) => {
            let mut guard = poisoned.into_inner();
            RegistryMutation {
                value: guard.remove(handle_id),
                poison_recovered: true,
            }
        }
    }
}

pub(super) fn insert_registry_entry(
    registry: &Mutex<HashMap<String, ClientSession>>,
    handle: ClientSession,
) -> RegistryMutation<()> {
    match registry.lock() {
        Ok(mut guard) => {
            guard.insert(handle.id().to_string(), handle);
            RegistryMutation {
                value: (),
                poison_recovered: false,
            }
        }
        Err(poisoned) => {
            let mut guard = poisoned.into_inner();
            guard.insert(handle.id().to_string(), handle);
            RegistryMutation {
                value: (),
                poison_recovered: true,
            }
        }
    }
}

pub(super) fn report_client_registry_recovery(context: &str, handle_id: &str) {
    crate::process::report!(
        "webtransport-native: {} client handle registry mutex was poisoned; recovered entry mutation for {}",
        context,
        handle_id
    );
}

pub(super) fn remove_client_registry_entry(
    handle_id: &str,
) -> RegistryMutation<Option<ClientSession>> {
    remove_registry_entry(&CLIENT_HANDLE_REGISTRY, handle_id)
}

/// Queues a session's close for JavaScript. A handle the connect callback has
/// not taken yet stays in the registry: the session was established, so the
/// callback still hands it over and its `closed` reports this close. Only
/// `take_client_session` and a failed callback delivery remove entries.
///
/// Called once, after the session's ended flag is set, so the callback is
/// released here. A taken session's environment no longer has to close it;
/// an untaken one stays noted for its take, or the teardown, to remove (see
/// `take_client_session`, which forgets one it finds already ended).
pub(super) fn deliver_session_closed(
    on_closed: &TsfnSlot<ThreadsafeFunction<ClientSessionClosed, ErrorStrategy::Fatal>>,
    closed: ClientSessionClosed,
) {
    note_session_ended(&closed.id);
    let status = on_closed
        .with(|tsfn| tsfn.call(closed, ThreadsafeFunctionCallMode::NonBlocking))
        .unwrap_or(napi::Status::Closing);
    on_closed.release();
    crate::tsfn_status::report_tsfn_status("on_closed", status);
}

/// The session's ended flag is set. Taken, its environment no longer has to
/// close it; untaken, it stays noted until its take or the teardown removes
/// it. The registry lock orders this against a take, which forgets a session
/// it finds ended, so one of the two always forgets it.
pub(super) fn note_session_ended(handle_id: &str) {
    let untaken = CLIENT_HANDLE_REGISTRY
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .contains_key(handle_id);
    if !untaken {
        super::env_teardown::forget(handle_id);
    }
}

/// Runs a connect to the result its callback gets. A panic in it reports
/// `E_INTERNAL` and takes back a session it had already registered, whose id
/// the caller never learns.
pub(super) async fn connect_outcome(
    registered: &OnceLock<String>,
    connect: impl std::future::Future<Output = ConnectResult>,
) -> ConnectResult {
    if let Some(result) = crate::panic_guard::catch_task_panic("client connect", connect).await {
        return result;
    }
    let reason = "E_INTERNAL: connect task panicked".to_string();
    if let Some(id) = registered.get() {
        super::env_teardown::forget(id);
        let removal = remove_client_registry_entry(id);
        if removal.poison_recovered {
            report_client_registry_recovery("connect panic cleanup", id);
        }
        if let Some(handle) = removal.value {
            handle.close(0, reason.clone());
        }
    }
    ConnectResult::Err(crate::error::WtError::exact(reason))
}

pub(super) fn handle_connect_callback_status(success_id: Option<&str>, status: napi::Status) {
    crate::tsfn_status::report_tsfn_status("connect", status);
    if status == napi::Status::Ok {
        return;
    }
    if let Some(handle_id) = success_id {
        super::env_teardown::forget(handle_id);
        let removal = remove_client_registry_entry(handle_id);
        if removal.poison_recovered {
            report_client_registry_recovery("connect callback cleanup", handle_id);
        }
        if let Some(handle) = removal.value {
            handle.close(0, connect_callback_close_reason(status));
        }
    }
}

/// The reason a connect whose callback could not be delivered closes with.
/// `Closing` is the environment's teardown (see `env_teardown`), which closes
/// quietly like the cleanup hook does; anything else is an internal failure.
pub(super) fn connect_callback_close_reason(status: napi::Status) -> String {
    if status == napi::Status::Closing {
        String::new()
    } else {
        format!("E_INTERNAL: connect callback delivery failed: {status:?}")
    }
}

#[cfg(test)]
#[path = "registry_tests.rs"]
mod tests;
