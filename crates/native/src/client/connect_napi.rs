//! N-API connect and take_client_session entrypoints.

use super::{
    CLIENT_HANDLE_REGISTRY, ClientConfig, ClientSessionClosed, ClientSessionHandle, ConnectResult,
    connect_outcome, deliver_session_closed, handle_connect_callback_status, insert_registry_entry,
    remove_client_registry_entry, report_client_registry_recovery, run_connect,
};
use crate::CLIENT_RUNTIME;
use crate::error::WtResult;
use crate::limits::Limits;
use crate::napi_error::IntoNapi;
use crate::options_json;
use crate::tsfn_slot::{Abandon, TsfnSlot};
use napi::threadsafe_function::{ErrorStrategy, ThreadsafeFunction, ThreadsafeFunctionCallMode};
use napi::{Env, JsFunction, Result};
use napi_derive::napi;
use std::sync::Arc;

pub(super) struct ConnectRequest {
    limits: Limits,
    debug: bool,
    /// Malformed `limits` or `debug` throw from `connect`. Any other refusal
    /// reaches its callback.
    config: WtResult<ClientConfig>,
}

/// The part of `connect` that runs on the JavaScript thread before the
/// connect moves to the client runtime: it parses the options and resolves
/// the process-wide knobs the session workers read. JavaScript's
/// `process.env` writes call `setenv` without Rust's environment lock, so a
/// knob first read on a worker could race one; read here, it cannot.
pub(super) fn parse_connect_request(opts_json: &str) -> WtResult<ConnectRequest> {
    super::datagrams::client_datagram_retain_enabled();
    let opts = options_json::client_options_from_json(opts_json)?;
    let (limits, _) = options_json::client_limits(&opts)?;
    Ok(ConnectRequest {
        limits,
        debug: options_json::bool_field(&opts, "debug")?,
        config: options_json::client_config(&opts),
    })
}

/// Connect to a WebTransport server. Calls callback(err, handleId) when done.
/// On success, use takeClientSession(handleId) to get the handle.
///
/// `log`, when given, receives this connect's log events in batches; it is
/// released once the connect fails or its session ends.
#[napi]
pub fn connect(
    env: Env,
    url: String,
    opts_json: String,
    on_closed: JsFunction,
    callback: JsFunction,
    log: Option<JsFunction>,
) -> Result<()> {
    let mut env = env;
    let env_key = super::env_teardown::watch_env(&mut env)?;
    crate::napi_error::catch_panic(|| {
        connect_inner(env_key, url, opts_json, on_closed, callback, log)
    })
}

fn connect_inner(
    env_key: usize,
    url: String,
    opts_json: String,
    on_closed: JsFunction,
    callback: JsFunction,
    log: Option<JsFunction>,
) -> Result<()> {
    let on_closed_tsfn: ThreadsafeFunction<ClientSessionClosed, ErrorStrategy::Fatal> = on_closed
        .create_threadsafe_function(
            0,
            |ctx: napi::threadsafe_function::ThreadSafeCallContext<ClientSessionClosed>| {
                let v = &ctx.value;
                let mut evt = ctx.env.create_object()?;
                evt.set("name", "session_closed")?;
                evt.set("id", v.id.as_str())?;
                if let Some(c) = v.code {
                    evt.set("code", c)?;
                }
                if let Some(r) = &v.reason {
                    evt.set("reason", r.as_str())?;
                }
                let mut arr = ctx.env.create_array_with_length(1)?;
                arr.set_element(0, evt)?;
                Ok(vec![arr])
            },
        )
        .map_err(|e| {
            napi::Error::from_reason(format!(
                "E_INTERNAL: failed to create client onClosed callback bridge: {}",
                e
            ))
        })?;

    let callback_tsfn: ThreadsafeFunction<ConnectResult, ErrorStrategy::Fatal> = callback
        .create_threadsafe_function(
            0,
            |ctx: napi::threadsafe_function::ThreadSafeCallContext<ConnectResult>| match &ctx.value
            {
                ConnectResult::Ok(handle_id) => {
                    let null = ctx.env.get_null()?.into_unknown();
                    let id_val = ctx.env.create_string(handle_id)?.into_unknown();
                    Ok(vec![null, id_val])
                }
                ConnectResult::Err(msg) => {
                    let err_str = ctx.env.create_string(msg)?.into_unknown();
                    let undef = ctx.env.get_undefined()?.into_unknown();
                    Ok(vec![err_str, undef])
                }
            },
        )?;

    let ConnectRequest {
        limits,
        debug,
        config,
    } = parse_connect_request(&opts_json).into_napi()?;
    let bp_timeout_ms = limits.backpressure_timeout_ms;
    let on_closed = Arc::new(TsfnSlot::new(on_closed_tsfn));
    let mut callbacks: Vec<Arc<dyn Abandon>> = vec![Arc::clone(&on_closed) as Arc<dyn Abandon>];
    let log_channel = match log {
        Some(log_fn) => {
            let sink = crate::log_callback_bridge(&log_fn)?;
            callbacks.push(sink.abandon_handle());
            crate::client_log::open_client_log_channel(CLIENT_RUNTIME.handle(), Some(sink), debug)
        }
        None => None,
    };

    CLIENT_RUNTIME.spawn(async move {
        let registered = std::sync::OnceLock::new();
        let connect = async {
            let connected = match &config {
                Ok(config) => run_connect(&url, config).await,
                Err(refusal) => Err(refusal.clone()),
            };
            match connected
                .map_err(|error| {
                    let error = error.to_string();
                    if let Some(chan) = &log_channel {
                        chan.for_connect(&crate::client_log::connect_target(&url))
                            .emit(crate::client_log::ClientLogEvent::ConnectFailed {
                                message: &error,
                            });
                    }
                    error
                })
                .map(|connected| {
                    let id = connected.id.clone();
                    let handle = ClientSessionHandle::spawn_session_task(
                        connected,
                        move |closed| deliver_session_closed(&on_closed, closed),
                        bp_timeout_ms,
                        limits,
                        log_channel,
                    );
                    let teardown = super::env_teardown::SessionTeardown {
                        close: Arc::downgrade(&handle.close_tx),
                        callbacks,
                    };
                    let _ = registered.set(id.clone());
                    let insertion = insert_registry_entry(&CLIENT_HANDLE_REGISTRY, handle);
                    if insertion.poison_recovered {
                        report_client_registry_recovery("connect registry insert", &id);
                    }
                    super::env_teardown::note_open(&id, env_key, teardown);
                    id
                }) {
                std::result::Result::Ok(id) => ConnectResult::Ok(id),
                std::result::Result::Err(msg) => ConnectResult::Err(msg),
            }
        };
        let result = connect_outcome(&registered, connect).await;
        let success_id = match &result {
            ConnectResult::Ok(id) => Some(id.clone()),
            ConnectResult::Err(_) => None,
        };
        let status = callback_tsfn.call(result, ThreadsafeFunctionCallMode::NonBlocking);
        handle_connect_callback_status(success_id.as_deref(), status);
    });

    Ok(())
}

/// Take the client session handle from the registry. Call after connect callback succeeds.
#[napi]
pub fn take_client_session(handle_id: String) -> Result<Option<ClientSessionHandle>> {
    crate::napi_error::catch_panic(|| take_client_session_inner(handle_id))
}

/// A taken session stays noted under its environment until it ends; one that
/// ended before its take is forgotten here, as its end found it untaken.
pub(super) fn take_client_session_inner(handle_id: String) -> Result<Option<ClientSessionHandle>> {
    let removal = remove_client_registry_entry(&handle_id);
    if removal.poison_recovered {
        report_client_registry_recovery("take client session", &handle_id);
    }
    let ended = removal
        .value
        .as_ref()
        .is_none_or(|handle| handle.closed.load(std::sync::atomic::Ordering::Acquire));
    if ended {
        super::env_teardown::forget(&handle_id);
    }
    Ok(removal.value)
}
