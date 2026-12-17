//! N-API connect and take_client_session entrypoints.

use super::{
    connect_outcome, deliver_session_closed, handle_connect_callback_status, insert_registry_entry,
    parse_client_limits, remove_client_registry_entry, report_client_registry_recovery,
    run_connect, ClientSessionClosed, ClientSessionHandle, ConnectResult, CLIENT_HANDLE_REGISTRY,
};
use crate::error::from_upstream_error as wt_from_upstream_error;
use crate::CLIENT_RUNTIME;
use napi::threadsafe_function::{ErrorStrategy, ThreadsafeFunction, ThreadsafeFunctionCallMode};
use napi::{Env, JsFunction, Result};
use napi_derive::napi;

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
    crate::panic_guard::catch_panic(|| {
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

    let client_limits = parse_client_limits(&opts_json).map_err(napi::Error::from_reason)?;
    let bp_timeout_ms = client_limits.backpressure_timeout_ms;
    let log_channel = match log {
        Some(log_fn) => crate::client_log::open_client_log_channel(
            CLIENT_RUNTIME.handle(),
            Some(crate::deliver_to_tsfn(crate::log_callback_bridge(&log_fn)?)),
            parse_log_debug(&opts_json),
        ),
        None => None,
    };

    CLIENT_RUNTIME.spawn(async move {
        let registered = std::sync::OnceLock::new();
        let connect = async {
            match run_connect(&url, opts_json)
                .await
                .map_err(|e| {
                    let error = wt_from_upstream_error(e.to_string());
                    if let Some(chan) = &log_channel {
                        chan.for_connect(&crate::client_log::connect_target(&url))
                            .emit(crate::client_log::ClientLogEvent::ConnectFailed {
                                message: &error.reason,
                            });
                    }
                    error
                })
                .map(
                    |(id, peer_ip, peer_port, conn, endpoint, release_guard, zero_rtt)| {
                        let handle = ClientSessionHandle::spawn_session_task(
                            id.clone(),
                            peer_ip,
                            peer_port,
                            conn,
                            endpoint,
                            release_guard,
                            move |closed| deliver_session_closed(&on_closed_tsfn, closed),
                            bp_timeout_ms,
                            client_limits,
                            zero_rtt,
                            log_channel,
                        );
                        let _ = registered.set(id.clone());
                        let insertion = insert_registry_entry(&CLIENT_HANDLE_REGISTRY, handle);
                        if insertion.poison_recovered {
                            report_client_registry_recovery("connect registry insert", &id);
                        }
                        super::env_teardown::note_untaken(&id, env_key);
                        id
                    },
                ) {
                std::result::Result::Ok(id) => ConnectResult::Ok(id),
                std::result::Result::Err(msg) => ConnectResult::Err(msg.to_string()),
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

/// `debug` in the connect options: log events keep their detail.
fn parse_log_debug(opts_json: &str) -> bool {
    serde_json::from_str::<serde_json::Value>(opts_json)
        .ok()
        .and_then(|opts| opts.get("debug")?.as_bool())
        .unwrap_or(false)
}

/// Take the client session handle from the registry. Call after connect callback succeeds.
#[napi]
pub fn take_client_session(handle_id: String) -> Result<Option<ClientSessionHandle>> {
    crate::panic_guard::catch_panic(|| take_client_session_inner(handle_id))
}

fn take_client_session_inner(handle_id: String) -> Result<Option<ClientSessionHandle>> {
    super::env_teardown::note_taken(&handle_id);
    let removal = remove_client_registry_entry(&handle_id);
    if removal.poison_recovered {
        report_client_registry_recovery("take client session", &handle_id);
    }
    Ok(removal.value)
}
