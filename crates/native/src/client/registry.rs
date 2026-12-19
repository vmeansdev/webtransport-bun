//! Client session registry, pool singleton, and terminal callback state.

use super::{ClientSessionClosed, ClientSessionHandle, ConnectResult};
use crate::client_pool;
use crate::error::{WtCode, WtError};
use crate::tsfn_slot::TsfnSlot;
use napi::threadsafe_function::{ErrorStrategy, ThreadsafeFunction, ThreadsafeFunctionCallMode};
use once_cell::sync::Lazy;
use std::collections::HashMap;
use std::sync::atomic::AtomicU64;
use std::sync::{Mutex, OnceLock};

pub(super) static CLIENT_SESSION_ID_COUNTER: AtomicU64 = AtomicU64::new(0);
pub(super) static CLIENT_SESSION_ID_SEED: Lazy<u64> = Lazy::new(|| {
    use std::collections::hash_map::DefaultHasher;
    use std::hash::{Hash, Hasher};
    let mut h = DefaultHasher::new();
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos()
        .hash(&mut h);
    std::process::id().hash(&mut h);
    // Mix in a client-specific discriminator so client and server seeds differ
    "client".hash(&mut h);
    h.finish()
});
pub(super) static CLIENT_HANDLE_REGISTRY: Lazy<Mutex<HashMap<String, ClientSessionHandle>>> =
    Lazy::new(|| Mutex::new(HashMap::new()));
pub(super) static CLIENT_POOL: Lazy<std::sync::Arc<client_pool::ClientPoolManager>> =
    Lazy::new(|| std::sync::Arc::new(client_pool::ClientPoolManager::new()));

pub(super) struct RegistryMutation<T> {
    pub(super) value: T,
    pub(super) poison_recovered: bool,
}

pub(super) fn remove_registry_entry(
    registry: &Mutex<HashMap<String, ClientSessionHandle>>,
    handle_id: &str,
) -> RegistryMutation<Option<ClientSessionHandle>> {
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
    registry: &Mutex<HashMap<String, ClientSessionHandle>>,
    handle: ClientSessionHandle,
) -> RegistryMutation<()> {
    match registry.lock() {
        Ok(mut guard) => {
            guard.insert(handle.id.clone(), handle);
            RegistryMutation {
                value: (),
                poison_recovered: false,
            }
        }
        Err(poisoned) => {
            let mut guard = poisoned.into_inner();
            guard.insert(handle.id.clone(), handle);
            RegistryMutation {
                value: (),
                poison_recovered: true,
            }
        }
    }
}

pub(super) fn report_client_registry_recovery(context: &str, handle_id: &str) {
    crate::runtime_events::report_stderr!(
        "webtransport-native: {} client handle registry mutex was poisoned; recovered entry mutation for {}",
        context,
        handle_id
    );
}

pub(super) fn remove_client_registry_entry(
    handle_id: &str,
) -> RegistryMutation<Option<ClientSessionHandle>> {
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
    crate::report_tsfn_status("on_closed", status);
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
            handle.initiate_close(0, reason.clone());
        }
    }
    ConnectResult::Err(reason)
}

pub(super) fn handle_connect_callback_status(success_id: Option<&str>, status: napi::Status) {
    crate::report_tsfn_status("connect", status);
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
            handle.initiate_close(0, connect_callback_close_reason(status));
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

/// Turn a failed WebTransport connect into its stable code. Shared by the
/// dedicated and the pooled connect paths.
pub(crate) fn map_connecting_error(err: wtransport::error::ConnectingError) -> WtError {
    use wtransport::error::{ConnectingError, ConnectionError};
    match err {
        // Certificate verification failed on either side (unknown issuer,
        // name mismatch, a server with no certificate for the requested SNI):
        // the handshake ended with a QUIC CRYPTO_ERROR.
        ConnectingError::ConnectionError(conn_err) if conn_err.is_tls_handshake_failure() => {
            WtError::new(WtCode::ETls, format!("TLS handshake failed: {conn_err}"))
        }
        ConnectingError::SessionRejected => WtError::new(
            WtCode::ERateLimited,
            "server rejected WebTransport session request".to_string(),
        ),
        // A server at maxHandshakesInFlight answers CONNECTION_REFUSED. It is
        // the same transient admission signal as a maxSessions close, so it
        // gets the same code, which callers already retry with backoff.
        ConnectingError::ConnectionError(ConnectionError::ConnectionClosed(close))
            if close.is_connection_refused() =>
        {
            WtError::new(
                WtCode::ELimitExceeded,
                "server refused the connection (admission limit; retry with backoff)".to_string(),
            )
        }
        // A server closing the connection before the handshake completed (a
        // native server shutting down does) sends its application close as a
        // bare APPLICATION_ERROR: QUIC carries no code or reason that early.
        ConnectingError::ConnectionError(ConnectionError::ConnectionClosed(close))
            if close.is_application_close_in_handshake() =>
        {
            WtError::new(
                WtCode::ESessionClosed,
                "the server closed the connection during the handshake".to_string(),
            )
        }
        other => WtError::foreign(other.to_string()),
    }
}
