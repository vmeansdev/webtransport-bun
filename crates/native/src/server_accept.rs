//! Server endpoint construction and accept-loop bootstrap.

mod accept_loop;
mod datagram_loop;
mod handshake;
mod session_counters;
mod session_driver;
mod session_end;
mod stream_accept;
mod stream_create;

#[cfg(test)]
pub(crate) use session_counters::SessionCounters;
#[cfg(test)]
pub(crate) use stream_accept::{DISCARD_DRAIN_CONCURRENCY, run_bounded_discard};

use crate::runtime_events::{
    LogLevel, LogText, RATE_LIMIT_CLEANUP_ONCE, emit_log, send_startup_result,
};
use crate::{
    ack_cadence, client, limits, panic_guard, quic_lb, quic_runtime, rate_limit,
    reuseport_steering, server_metrics, server_spawn, server_tls, transport_memory, udp_send_batch,
};
use std::sync::Arc;
use tokio::sync::watch;
use wtransport::{Endpoint, ServerConfig};

pub(super) struct HandshakeAdmission {
    metrics: Arc<server_metrics::ServerMetrics>,
}

impl HandshakeAdmission {
    pub(super) fn new(metrics: Arc<server_metrics::ServerMetrics>) -> Self {
        Self { metrics }
    }
}

impl Drop for HandshakeAdmission {
    fn drop(&mut self) {
        self.metrics.release_handshake();
    }
}

/// Spawn the wtransport server loop on the dedicated runtime.
pub(crate) fn spawn_wtransport_server(
    spawn: server_spawn::ServerSpawn,
    shutdown_rx: watch::Receiver<()>,
    startup_tx: std::sync::mpsc::Sender<std::result::Result<u16, String>>,
) {
    if let Some(tx) = &spawn.log_tx {
        spawn.metrics.set_abandoned_stream_log(tx);
    }
    let owner_server_id = spawn.server_id;

    RATE_LIMIT_CLEANUP_ONCE.call_once(|| {
        spawn.engine.server_runtime().spawn(async {
            let mut interval = tokio::time::interval(std::time::Duration::from_secs(60));
            loop {
                interval.tick().await;
                rate_limit::cleanup_stale_entries(300.0);
            }
        });
    });

    let runtime = spawn.engine.server_runtime().clone();
    runtime.spawn(async move {
        panic_guard::spawn_quic_task_scoped(
            panic_guard::PanicScope::Server {
                engine: Arc::clone(&spawn.engine),
                owner: owner_server_id,
            },
            async move {
                let mut startup_tx = Some(startup_tx);
                let mut report_startup = |res: std::result::Result<u16, String>| {
                    send_startup_result(&mut startup_tx, res);
                };
                let built = build_server_endpoint(&spawn);
                let server_spawn::ServerSpawn {
                    engine,
                    metrics,
                    limits,
                    rate_limits,
                    session_tx,
                    log_tx,
                    debug: debug_logs,
                    early_data,
                    ..
                } = spawn;
                let server = match built {
                    Ok((endpoint, bound_port)) => {
                        emit_log(
                            &log_tx,
                            LogText::for_debug(debug_logs),
                            LogLevel::Info,
                            format_args!("endpoint created for port {}", bound_port),
                            None,
                            None,
                            None,
                        );
                        report_startup(Ok(bound_port));
                        endpoint
                    }
                    Err(msg) => {
                        emit_log(
                            &log_tx,
                            LogText::for_debug(debug_logs),
                            LogLevel::Error,
                            format_args!("{}", msg),
                            None,
                            None,
                            None,
                        );
                        report_startup(Err(msg));
                        return;
                    }
                };
                accept_loop::spawn_accept_loop(
                    server,
                    shutdown_rx.clone(),
                    handshake::AcceptCtx {
                        shutdown: shutdown_rx,
                        engine,
                        owner_server_id,
                        metrics,
                        limits,
                        rate_limits,
                        session_tx,
                        log_tx,
                        log_text: LogText::for_debug(debug_logs),
                        early_data,
                    },
                );
            },
        );
    });
}

fn build_server_endpoint(
    spawn: &server_spawn::ServerSpawn,
) -> std::result::Result<(Endpoint<wtransport::endpoint::endpoint_side::Server>, u16), String> {
    let server_spawn::ServerSpawn {
        engine,
        server_id: owner_server_id,
        limits,
        host,
        port,
        tls_resolver,
        congestion_control,
        early_data,
        qpack_max_table_capacity,
        bind,
        metrics,
        ..
    } = spawn;
    let (owner_server_id, port, congestion_control, enable_0rtt, qpack_max_table_capacity) = (
        *owner_server_id,
        *port,
        *congestion_control,
        early_data.accepts_0rtt(),
        *qpack_max_table_capacity,
    );
    let tls_config = server_tls::build_server_tls_config(Arc::clone(tls_resolver))?;
    let bind_addr = server_spawn::parse_bind_addr(host, port)?;
    let mut transport = wtransport::config::QuicTransportConfig::default();
    let memory_policy = transport_memory::TransportMemoryPolicy::from_limits(limits)
        .with_h1b_datagram_buffers(limits);
    let clamp_varint = |n: u64| -> wtransport::quinn::VarInt {
        wtransport::quinn::VarInt::from_u64(n.min(wtransport::quinn::VarInt::MAX.into_inner()))
            .unwrap_or(wtransport::quinn::VarInt::MAX)
    };
    transport.max_concurrent_bidi_streams(clamp_varint(limits::quinn_stream_cap(
        limits.max_streams_per_session_bidi,
    )));
    transport.max_concurrent_uni_streams(clamp_varint(limits::quinn_stream_cap(
        limits.max_streams_per_session_uni,
    )));
    memory_policy.apply_flow_control(&mut transport);
    memory_policy.apply_datagram_buffers(&mut transport);
    client::apply_congestion_controller(&mut transport, congestion_control);
    // Exception (A5, 4.9 sibling): this knob, the receive-runtime mode below
    // and the send-batch wait are each read once per process, inside the async
    // server start on a runtime worker, so that first read can race a
    // JavaScript setenv. Expiry: when the addon snapshots its environment
    // knobs on the JavaScript thread at module load.
    ack_cadence::apply(&mut transport, ack_cadence::server_ack_cadence_mode());

    let bound = match &bind.sharing {
        server_spawn::PortSharing::ReusePort { steering } => {
            let socket = server_spawn::bind_socket_with_options(
                bind_addr,
                server_spawn::SocketSharing::ReusePort,
                bind.udp_send_buffer_bytes,
            )
            .map_err(|e| format!("failed to bind reusePort socket: {}", e))?;
            if let Some(steering) = steering {
                reuseport_steering::install(&socket, steering)?;
            }
            ServerConfig::builder().with_bind_socket(socket)
        }
        server_spawn::PortSharing::Exclusive => match bind.udp_send_buffer_bytes {
            Some(send_buffer_bytes) => {
                let socket = server_spawn::bind_socket_with_options(
                    bind_addr,
                    server_spawn::SocketSharing::Exclusive,
                    Some(send_buffer_bytes),
                )
                .map_err(|e| format!("failed to bind socket: {}", e))?;
                ServerConfig::builder().with_bind_socket(socket)
            }
            #[cfg(target_os = "linux")]
            None => {
                let socket = server_spawn::bind_socket_with_options(
                    bind_addr,
                    server_spawn::SocketSharing::Exclusive,
                    None,
                )
                .map_err(|e| format!("failed to bind socket: {}", e))?;
                ServerConfig::builder().with_bind_socket(socket)
            }
            #[cfg(not(target_os = "linux"))]
            None => match bind_addr {
                std::net::SocketAddr::V6(v6) if server_spawn::binds_dual_stack(&bind_addr) => {
                    ServerConfig::builder()
                        .with_bind_address_v6(v6, wtransport::config::Ipv6DualStackConfig::Allow)
                }
                _ => ServerConfig::builder().with_bind_address(bind_addr),
            },
        },
    };

    let config_builder = bound
        .with_custom_tls_and_transport(tls_config, transport)
        .max_idle_timeout(Some(std::time::Duration::from_millis(
            limits.idle_timeout_ms,
        )))
        .map_err(|e| format!("failed to apply idle timeout: {:?}", e))?
        .keep_alive_interval(
            limits
                .effective_keep_alive_interval_ms()
                .map(std::time::Duration::from_millis),
        )
        .enable_0rtt(enable_0rtt)
        .qpack_max_table_capacity(qpack_max_table_capacity);
    let mut config = config_builder.build();
    if let Some(quic_lb) = bind.quic_lb.clone() {
        config
            .quic_endpoint_config_mut()
            .cid_generator(quic_lb::QuicLbCidGenerator::factory(quic_lb));
    }

    let split_runtime = match quic_runtime::server_recv_runtime_mode() {
        quic_runtime::RecvRuntimeMode::Dedicated => Some(
            quic_runtime::SplitRuntime::new(
                engine.server_runtime().clone(),
                owner_server_id,
                Arc::clone(&metrics.udp_socket),
                Arc::clone(&metrics.endpoint_cut),
            )
            .map_err(|e| format!("failed to create the dedicated QUIC receive runtime: {e}"))?,
        ),
        quic_runtime::RecvRuntimeMode::Shared => None,
    };
    let quinn_runtime: Arc<dyn wtransport::quinn::Runtime> = match &split_runtime {
        Some(rt) => Arc::clone(rt) as Arc<dyn wtransport::quinn::Runtime>,
        None => Arc::new(udp_send_batch::BatchedRuntime::new(
            wtransport::quinn::TokioRuntime,
            Arc::clone(&metrics.udp_socket),
            Arc::clone(&metrics.endpoint_cut),
        )),
    };
    let server = Endpoint::server_with_runtime(config, quinn_runtime)
        .map_err(|e| format!("failed to create endpoint: {:?}", e))?;
    let addr = server
        .local_addr()
        .map_err(|e| format!("failed to read bound address: {:?}", e))?;
    if let Some(rt) = &split_runtime {
        let spawns = rt.spawn_count();
        if spawns != 1 {
            return Err(format!(
                "dedicated QUIC receive runtime saw {spawns} spawns during endpoint construction, expected 1"
            ));
        }
    }
    Ok((server, addr.port()))
}
