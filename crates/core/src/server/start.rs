//! Starting a server from its configuration.

use super::{Server, ServerRuntimeState};
use crate::engine::EngineRef;
use crate::error::{WtCode, WtError, WtResult};
use crate::server_config::ServerConfig;
use crate::server_metrics::ServerMetrics;
use crate::server_spawn::{BindOptions, ServerSpawn, spawn_server_instance};
use crate::{LogEvent, SessionEvent, SessionRequest};
use std::sync::Arc;
use tokio::sync::mpsc;

/// Where a server sends what happens to it. An event without a channel is
/// not reported.
#[derive(Default)]
pub struct ServerEvents {
    pub sessions: Option<mpsc::Sender<SessionEvent>>,
    /// Each CONNECT to accept or reject; without it every one that the limits
    /// let through is accepted.
    pub requests: Option<mpsc::Sender<SessionRequest>>,
    pub log: Option<mpsc::Sender<LogEvent>>,
}

impl Server {
    /// Binds and starts accepting. Returns the server and the port it listens
    /// on, which the system chose when `config` asked for port 0.
    ///
    /// Blocks its thread until the socket is bound, for 5 seconds at most.
    pub fn start(
        engine: &EngineRef,
        config: ServerConfig,
        events: ServerEvents,
    ) -> WtResult<(Arc<Self>, u16)> {
        engine.start_server_runtime()?;
        config.validate()?;
        // Committed only once the server exists, so a start that fails cannot
        // consume the one process-wide configuration.
        if let Some(pacer) = &config.egress_pacer {
            crate::egress_pacer::check_config(pacer).map_err(invalid_pacer)?;
        }
        let tls_resolver = crate::server_tls::build_server_resolver(&config.tls)?;
        let metrics = Arc::new(ServerMetrics::default());
        let id = crate::engine::next_server_id();
        let (shutdown_tx, port) = spawn_server_instance(ServerSpawn {
            engine: Arc::clone(engine),
            server_id: id,
            metrics: Arc::clone(&metrics),
            limits: config.limits,
            rate_limits: config.rate_limits,
            host: config.host,
            port: config.port,
            session_tx: events.sessions.clone(),
            request_tx: events.requests,
            log_tx: events.log.clone(),
            tls_resolver: Arc::clone(&tls_resolver),
            congestion_control: config.congestion_control,
            debug: config.debug,
            early_data: config.early_data,
            qpack_max_table_capacity: config.qpack_max_table_capacity,
            bind: BindOptions {
                sharing: config.sharing,
                quic_lb: config.quic_lb,
                udp_send_buffer_bytes: crate::runtime_events::server_udp_send_buffer_bytes(),
            },
        })
        .map_err(|msg| WtError::exact(format!("E_INTERNAL: server startup failed: {msg}")))?;
        if let Some(pacer) = config.egress_pacer
            && let Err(msg) = crate::egress_pacer::install_config(pacer)
        {
            // Only a start on another thread can make this fail after the
            // check above. This server then goes, rather than run without the
            // pacer it asked for.
            let _ = shutdown_tx.send(());
            return Err(invalid_pacer(msg));
        }
        let state = ServerRuntimeState {
            shutdown_tx: Some(shutdown_tx),
            tls_resolver,
            explicit_default_cert: !config.tls.self_signed,
        };
        let server = Self::new(engine, id, metrics, events.sessions, events.log, state);
        Ok((server, port))
    }
}

fn invalid_pacer(detail: impl std::fmt::Display) -> WtError {
    WtError::new(WtCode::EInvalidArgument, detail.to_string())
}
