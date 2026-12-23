//! ServerHandle construction and N-API callback wiring.

use super::*;

use crate::napi_error::OrThrow;
use crate::options_json::{ServerArgs, server_config};
use crate::server::{Server, ServerEvents};

impl ServerHandle {
    /// Test-only constructor that skips NAPI Env / JS callbacks.
    #[cfg(test)]
    pub(crate) fn for_test(
        server_id: u64,
        port: u32,
        metrics: Arc<crate::server_metrics::ServerMetrics>,
        state: ServerRuntimeState,
    ) -> Self {
        Self {
            port,
            core: Arc::new(ServerCore {
                server: Server::new(crate::host::engine(), server_id, metrics, None, None, state),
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
            crate::panic_guard::set_panic_log_verbose(config.debug);
            let events = ServerEvents {
                sessions: session_tx,
                requests: None,
                log: log_tx,
            };
            let (server, bound_port) =
                Server::start(crate::host::engine(), config, events).or_throw(env)?;
            let core = Arc::new(ServerCore { server, callbacks });
            super::teardown::note_open(&core, env_key);
            Ok(Self {
                // Prefer OS-reported bind port so port:0 surfaces a real listen port to JS.
                port: u32::from(bound_port),
                core,
            })
        })
    }
}
