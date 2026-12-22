//! ServerHandle construction and N-API callback wiring.

use super::*;

use crate::options_json::{ServerArgs, invalid_argument, server_config};
use crate::server_config::ServerConfig;
use crate::server_spawn::spawn_server_instance;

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
            port,
            core: Arc::new(ServerCore {
                server_id,
                metrics,
                session_tx: Mutex::new(None),
                log_tx: Mutex::new(None),
                state: Mutex::new(state),
                runtime: tokio::runtime::Handle::current(),
                callbacks: Vec::new(),
                closing: Default::default(),
            }),
        }
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "takes the JS ServerHandle constructor arguments unchanged, as napi passes them"
    )]
    pub(super) fn new_impl(
        mut env: Env,
        port: u32,
        host: String,
        debug: bool,
        tls_config_json: String,
        limits_json: String,
        rate_limits_json: String,
        server_opts_json: String,
        on_session: JsFunction,
        log_fn: JsFunction,
    ) -> Result<Self> {
        // Before the server exists, so a refused hook refuses the create.
        let env_key = super::teardown::watch_env(&mut env)?;
        crate::napi_error::catch_panic(|| {
            let session_sink = session_callback_bridge(&on_session)?;
            let log_sink = crate::log_callback_bridge(&log_fn)?;
            let callbacks = vec![session_sink.abandon_handle(), log_sink.abandon_handle()];

            let session_tx = Some(crate::spawn_event_batcher(
                crate::RUNTIME.handle(),
                512,
                64,
                5,
                session_sink,
            ));
            let log_tx = Some(crate::spawn_event_batcher(
                crate::RUNTIME.handle(),
                512,
                128,
                10,
                log_sink,
            ));

            let metrics = Arc::new(ServerMetrics::default());
            let config = server_config(ServerArgs {
                host: &host,
                port,
                debug,
                options: &server_opts_json,
                limits: &limits_json,
                rate_limits: &rate_limits_json,
                tls: &tls_config_json,
            })
            .into_napi()?;
            // Committed only once the server exists, so a create that fails
            // cannot consume the one process-wide configuration.
            if let Some(pacer) = &config.egress_pacer {
                crate::egress_pacer::check_config(pacer)
                    .map_err(invalid_argument)
                    .into_napi()?;
            }
            crate::panic_guard::set_panic_log_verbose(config.debug);
            let tls_resolver = crate::server_tls::build_server_resolver(&config.tls)
                .map_err(crate::error::WtError::from)
                .into_napi()?;
            let ServerConfig {
                host,
                port,
                tls,
                limits,
                rate_limits,
                congestion_control,
                early_data,
                qpack_max_table_capacity,
                sharing,
                quic_lb,
                egress_pacer,
                debug,
            } = config;

            let server_id = SERVER_ID_COUNTER.fetch_add(1, Ordering::Relaxed);
            let (shutdown_tx, bound_port) =
                spawn_server_instance(crate::server_spawn::ServerSpawn {
                    server_id,
                    metrics: Arc::clone(&metrics),
                    limits,
                    rate_limits,
                    host,
                    port,
                    session_tx: session_tx.clone(),
                    log_tx: log_tx.clone(),
                    tls_resolver: Arc::clone(&tls_resolver),
                    congestion_control,
                    debug,
                    early_data,
                    qpack_max_table_capacity,
                    bind: crate::server_spawn::BindOptions {
                        sharing,
                        quic_lb,
                        udp_send_buffer_bytes: crate::server_udp_send_buffer_bytes(),
                    },
                })
                .map_err(|msg| {
                    napi::Error::from_reason(format!("E_INTERNAL: server startup failed: {}", msg))
                })?;
            if let Some(cfg) = egress_pacer {
                // The server is up; now the configuration is the process's.
                // Only a concurrent create from another JS thread can make this
                // fail after the pre-flight, and then this server is torn down
                // rather than left running without the pacer it asked for.
                if let Err(msg) = crate::egress_pacer::install_config(cfg) {
                    let _ = shutdown_tx.send(());
                    return Err(invalid_argument(msg).into_napi());
                }
            }

            let core = Arc::new(ServerCore {
                server_id,
                metrics,
                session_tx: Mutex::new(session_tx),
                log_tx: Mutex::new(log_tx),
                state: Mutex::new(ServerRuntimeState {
                    shutdown_tx: Some(shutdown_tx),
                    tls_resolver,
                    explicit_default_cert: !tls.self_signed,
                }),
                runtime: crate::RUNTIME.handle().clone(),
                callbacks,
                closing: Default::default(),
            });
            super::teardown::note_open(&core, env_key);
            Ok(Self {
                // Prefer OS-reported bind port so port:0 surfaces a real listen port to JS.
                port: u32::from(bound_port),
                core,
            })
        })
    }
}

fn session_callback_bridge(on_session: &JsFunction) -> Result<crate::TsfnSink<SessionEvent>> {
    crate::tsfn_sink(on_session, "onSession", |env, event: &SessionEvent| {
        let mut evt = env.create_object()?;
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
        Ok(evt)
    })
}
