//! ServerHandle construction and N-API callback wiring.

use super::*;

use crate::error::WtError;
use crate::napi_error::{OrThrow, throw};
use crate::options_json::{ServerArgs, invalid_argument, server_config};
use crate::server::Server;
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
                server: Server::new(crate::host::engine(), server_id, metrics, None, None, state),
                runtime: tokio::runtime::Handle::current(),
                callbacks: Vec::new(),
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
            crate::host::engine().start_server_runtime().or_throw(env)?;
            let session_sink = crate::event_sink_napi::session_callback_bridge(&on_session)?;
            let log_sink = crate::event_sink_napi::log_callback_bridge(&log_fn)?;
            let callbacks = vec![session_sink.abandon_handle(), log_sink.abandon_handle()];

            let session_tx = Some(crate::event_batcher::spawn_event_batcher(
                crate::host::server_runtime(),
                512,
                64,
                5,
                session_sink,
            ));
            let log_tx = Some(crate::event_batcher::spawn_event_batcher(
                crate::host::server_runtime(),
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
            .or_throw(env)?;
            // Committed only once the server exists, so a create that fails
            // cannot consume the one process-wide configuration.
            if let Some(pacer) = &config.egress_pacer {
                crate::egress_pacer::check_config(pacer)
                    .map_err(invalid_argument)
                    .or_throw(env)?;
            }
            crate::panic_guard::set_panic_log_verbose(config.debug);
            let tls_resolver = crate::server_tls::build_server_resolver(&config.tls)
                .map_err(crate::error::WtError::from)
                .or_throw(env)?;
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

            let server_id = crate::engine::next_server_id();
            let (shutdown_tx, bound_port) =
                spawn_server_instance(crate::server_spawn::ServerSpawn {
                    engine: Arc::clone(crate::host::engine()),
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
                        udp_send_buffer_bytes: crate::runtime_events::server_udp_send_buffer_bytes(
                        ),
                    },
                })
                .map_err(|msg| {
                    throw(
                        env,
                        WtError::exact(format!("E_INTERNAL: server startup failed: {msg}")),
                    )
                })?;
            if let Some(cfg) = egress_pacer {
                // The server is up; now the configuration is the process's.
                // Only a concurrent create from another JS thread can make this
                // fail after the pre-flight, and then this server is torn down
                // rather than left running without the pacer it asked for.
                if let Err(msg) = crate::egress_pacer::install_config(cfg) {
                    let _ = shutdown_tx.send(());
                    return Err(throw(env, invalid_argument(msg)));
                }
            }

            let core = Arc::new(ServerCore {
                server: Server::new(
                    crate::host::engine(),
                    server_id,
                    metrics,
                    session_tx,
                    log_tx,
                    ServerRuntimeState {
                        shutdown_tx: Some(shutdown_tx),
                        tls_resolver,
                        explicit_default_cert: !tls.self_signed,
                    },
                ),
                runtime: crate::host::server_runtime().clone(),
                callbacks,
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
