//! ServerHandle construction and N-API callback wiring.

use super::*;

mod opts;
use opts::{parse_server_opts, ServerOpts};

impl ServerHandle {
    /// Test-only constructor that skips NAPI Env / JS callbacks.
    #[cfg(test)]
    pub(crate) fn for_test(
        server_id: u64,
        port: u32,
        metrics: Arc<ServerMetrics>,
        state: ServerRuntimeState,
    ) -> Self {
        Self {
            server_id,
            port,
            metrics,
            session_tx: Mutex::new(None),
            log_tx: Mutex::new(None),
            state: Mutex::new(state),
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn new_impl(
        _env: Env,
        port: u32,
        host: String,
        debug: bool,
        tls_config_json: String,
        _limits_json: String,
        _rate_limits_json: String,
        server_opts_json: String,
        on_session: JsFunction,
        log_fn: JsFunction,
    ) -> Result<Self> {
        panic_guard::catch_panic(|| {
            let session_tsfn = create_session_tsfn(on_session)?;
            let log_tsfn = create_log_tsfn(log_fn)?;

            let session_tx = Some(crate::spawn_event_batcher(session_tsfn, 64, 5));
            let log_tx = Some(crate::spawn_event_batcher(log_tsfn, 128, 10));

            let metrics = Arc::new(ServerMetrics::default());
            let ServerOpts {
                congestion_control,
                enable_0rtt,
                allow_early_session,
                qpack_max_table_capacity,
                reuse_port,
                quic_lb,
                steering,
                pacer_config,
                limits,
                rate_limits,
                port_u16,
                udp_send_buffer_bytes,
            } = parse_server_opts(
                &server_opts_json,
                &_limits_json,
                &_rate_limits_json,
                debug,
                port,
            )?;

            let server_id = SERVER_ID_COUNTER.fetch_add(1, Ordering::Relaxed);
            let tls_config = parse_tls_resolver_config(&tls_config_json)
                .map_err(|refusal| napi::Error::from_reason(refusal.to_string()))?;
            let tls_resolver = if !tls_config.default_cert_pem.trim().is_empty()
                && !tls_config.default_key_pem.trim().is_empty()
            {
                crate::server_tls::build_live_resolver_from_config(&tls_config)
            } else {
                crate::server_tls::build_default_dev_resolver()
                    .map_err(crate::server_tls::TlsRefusal::material)
            }
            .map_err(|refusal| napi::Error::from_reason(refusal.to_string()))?;
            let (shutdown_tx, bound_port) = spawn_server_instance(
                server_id,
                Arc::clone(&metrics),
                &limits,
                &rate_limits,
                &host,
                port_u16,
                &session_tx,
                &log_tx,
                Arc::clone(&tls_resolver),
                congestion_control,
                debug,
                enable_0rtt,
                allow_early_session,
                qpack_max_table_capacity,
                crate::server_spawn::BindOptions {
                    reuse_port,
                    quic_lb,
                    steering,
                    udp_send_buffer_bytes,
                },
                1,
            )
            .map_err(|msg| {
                napi::Error::from_reason(format!("E_INTERNAL: server startup failed: {}", msg))
            })?;
            if let Some(cfg) = pacer_config {
                // The server is up; now the configuration is the process's.
                // Only a concurrent create from another JS thread can make this
                // fail after the pre-flight, and then this server is torn down
                // rather than left running without the pacer it asked for.
                if let Err(msg) = crate::egress_pacer::install_config(cfg) {
                    let _ = shutdown_tx.send(());
                    return Err(napi::Error::from_reason(format!(
                        "E_INVALID_ARGUMENT: {}",
                        msg
                    )));
                }
            }

            Ok(Self {
                server_id,
                // Prefer OS-reported bind port so port:0 surfaces a real listen port to JS.
                port: u32::from(bound_port),
                metrics,
                session_tx: Mutex::new(session_tx),
                log_tx: Mutex::new(log_tx),
                state: Mutex::new(ServerRuntimeState {
                    shutdown_tx: Some(shutdown_tx),
                    tls_resolver,
                    explicit_default_cert: !tls_config.default_cert_pem.trim().is_empty()
                        && !tls_config.default_key_pem.trim().is_empty(),
                    closed: false,
                }),
            })
        })
    }
}

fn create_session_tsfn(
    on_session: JsFunction,
) -> Result<ThreadsafeFunction<Vec<SessionEvent>, ErrorStrategy::Fatal>> {
    on_session
        .create_threadsafe_function(
            0,
            |ctx: napi::threadsafe_function::ThreadSafeCallContext<Vec<SessionEvent>>| {
                let mut arr = ctx.env.create_array_with_length(ctx.value.len())?;
                for (i, event) in ctx.value.iter().enumerate() {
                    let mut evt = ctx.env.create_object()?;
                    match event {
                        crate::SessionEvent::Accepted(v) => {
                            evt.set("name", "session")?;
                            evt.set("id", v.id.as_str())?;
                            evt.set("peerIp", v.peer_ip.as_str())?;
                            evt.set("peerPort", v.peer_port)?;
                        }
                        crate::SessionEvent::Closed { id, code, reason } => {
                            evt.set("name", "session_closed")?;
                            evt.set("id", id.as_str())?;
                            if let Some(c) = code {
                                evt.set("code", *c)?;
                            }
                            if let Some(r) = reason {
                                evt.set("reason", r.as_str())?;
                            }
                        }
                    }
                    arr.set_element(i as u32, evt)?;
                }
                Ok(vec![arr])
            },
        )
        .map_err(|e| {
            napi::Error::from_reason(format!(
                "E_INTERNAL: failed to create onSession callback bridge: {}",
                e
            ))
        })
}

fn create_log_tsfn(
    log_fn: JsFunction,
) -> Result<ThreadsafeFunction<Vec<LogEvent>, ErrorStrategy::Fatal>> {
    log_fn
        .create_threadsafe_function(
            0,
            |ctx: napi::threadsafe_function::ThreadSafeCallContext<Vec<LogEvent>>| {
                let mut arr = ctx.env.create_array_with_length(ctx.value.len())?;
                for (i, le) in ctx.value.iter().enumerate() {
                    let mut evt = ctx.env.create_object()?;
                    evt.set("level", le.level.as_str())?;
                    evt.set("msg", le.msg.as_str())?;
                    if let Some(ref sid) = le.session_id {
                        evt.set("sessionId", sid.as_str())?;
                    }
                    if let Some(ref ip) = le.peer_ip {
                        evt.set("peerIp", ip.as_str())?;
                    }
                    if let Some(p) = le.peer_port {
                        evt.set("peerPort", p)?;
                    }
                    arr.set_element(i as u32, evt)?;
                }
                Ok(vec![arr])
            },
        )
        .map_err(|e| {
            napi::Error::from_reason(format!(
                "E_INTERNAL: failed to create log callback bridge: {}",
                e
            ))
        })
}
