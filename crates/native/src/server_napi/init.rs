//! ServerHandle construction and N-API callback wiring.

use super::*;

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
            let session_tsfn: ThreadsafeFunction<Vec<SessionEvent>, ErrorStrategy::Fatal> =
                on_session
                    .create_threadsafe_function(
                        0,
                        |ctx: napi::threadsafe_function::ThreadSafeCallContext<
                            Vec<SessionEvent>,
                        >| {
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
                    })?;

            let log_tsfn: ThreadsafeFunction<Vec<LogEvent>, ErrorStrategy::Fatal> = log_fn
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
                })?;

            let session_tx = Some(crate::spawn_event_batcher(session_tsfn, 64, 5));
            let log_tx = Some(crate::spawn_event_batcher(log_tsfn, 128, 10));

            let metrics = Arc::new(ServerMetrics::default());
            let server_opts: serde_json::Value =
                serde_json::from_str(&server_opts_json).unwrap_or(serde_json::Value::Null);
            let congestion_control = crate::client::parse_congestion_control(&server_opts)
                .map_err(napi::Error::from_reason)?;
            let enable_0rtt = server_opts
                .get("enable0Rtt")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            // Replay-safety opt-out: surface 0-RTT sessions before the
            // handshake is confirmed. Off by default (session establishment
            // is the replayable unit).
            let allow_early_session = server_opts
                .get("allowEarlySession")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            // QPACK dynamic-table capacity to advertise (0 = static-only default).
            let qpack_max_table_capacity =
                crate::client::parse_qpack_max_table_capacity(&server_opts)
                    .map_err(napi::Error::from_reason)?;
            // SO_REUSEPORT on the bind socket. Kernel steering is 4-tuple
            // hashed, so this is for eBPF-steered and bench topologies, not a
            // general balancing answer (docs/OPERATIONS.md).
            let reuse_port = server_opts
                .get("reusePort")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            if reuse_port && !crate::server_spawn::reuse_port_supported() {
                return Err(napi::Error::from_reason(format!(
                    "E_UNSUPPORTED_ARGUMENT: {}",
                    crate::server_spawn::REUSE_PORT_UNSUPPORTED
                )));
            }
            // QUIC-LB connection IDs: this instance's server ID in the clear so
            // an L4 balancer routes by CID rather than by 4-tuple. Absent leaves
            // quinn's default CIDs (docs/OPERATIONS.md).
            let quic_lb = crate::quic_lb::parse_quic_lb_options(&server_opts)
                .map_err(|msg| napi::Error::from_reason(format!("E_INVALID_ARGUMENT: {}", msg)))?;
            // CID steering for the reuseport group. Steering without reusePort
            // has no group to steer, and steering without quicLb is 100%
            // hash-fallback while looking configured — both are refused rather
            // than half-honored.
            let steering = crate::reuseport_steering::parse_steering_options(&server_opts)
                .map_err(|msg| napi::Error::from_reason(format!("E_INVALID_ARGUMENT: {}", msg)))?;
            if steering.is_some() {
                if !crate::reuseport_steering::steering_supported() {
                    return Err(napi::Error::from_reason(format!(
                        "E_UNSUPPORTED_ARGUMENT: {}",
                        crate::reuseport_steering::STEERING_UNSUPPORTED
                    )));
                }
                if !reuse_port {
                    return Err(napi::Error::from_reason(
                        "E_INVALID_ARGUMENT: reusePortSteering requires reusePort: true"
                            .to_string(),
                    ));
                }
                if quic_lb.is_none() {
                    return Err(napi::Error::from_reason(
                        "E_INVALID_ARGUMENT: reusePortSteering requires quicLb — \
                         without QUIC-LB CIDs every packet falls back to the \
                         kernel hash and the steering program steers nothing"
                            .to_string(),
                    ));
                }
            }
            // The experimental egress pacer (`egressPacer`): process-wide, so
            // the first configuration wins and a conflicting one is refused.
            // The JS facade has already validated the shape.
            // Checked here, committed only after the server exists (below), so
            // a createServer that fails cannot consume the one configuration.
            let pacer_config = match server_opts.get("egressPacer").filter(|v| v.is_object()) {
                Some(pacer) => {
                    let field = |k: &str| pacer.get(k).and_then(|v| v.as_u64());
                    let wanted = crate::egress_pacer::option_config(
                        field("pps"),
                        field("clump"),
                        field("queueMs"),
                    )
                    .and_then(|cfg| crate::egress_pacer::check_config(&cfg).map(|()| cfg))
                    .map_err(|msg| {
                        napi::Error::from_reason(format!("E_INVALID_ARGUMENT: {}", msg))
                    })?;
                    Some(wanted)
                }
                None => None,
            };
            let limits = crate::limits::Limits::from_json(&_limits_json)
                .map_err(napi::Error::from_reason)?;
            let rate_limits = crate::rate_limit::RateLimits::from_json(&_rate_limits_json)
                .map_err(napi::Error::from_reason)?;
            crate::panic_guard::set_panic_log_verbose(debug);
            let port_u16 = port.min(65535) as u16;
            if reuse_port && port_u16 == 0 {
                return Err(napi::Error::from_reason(
                    "E_INVALID_ARGUMENT: reusePort requires an explicit port; \
                     port 0 asks the OS for a fresh ephemeral port per instance, \
                     so nothing shares a port"
                        .to_string(),
                ));
            }
            let udp_send_buffer_bytes = crate::server_udp_send_buffer_bytes().map_err(|msg| {
                napi::Error::from_reason(format!("E_INTERNAL: server startup failed: {}", msg))
            })?;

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
