//! Server option parsing and validation for `ServerHandle::new_impl`.

use super::*;
use crate::error::WtError;
use crate::options_json::{bool_field, invalid_argument, object_field};

pub(super) struct ServerOpts {
    pub(super) congestion_control: crate::client::CongestionControlMode,
    pub(super) early_data: crate::server_spawn::EarlyData,
    pub(super) qpack_max_table_capacity: u64,
    pub(super) sharing: crate::server_spawn::PortSharing,
    pub(super) quic_lb: Option<crate::quic_lb::QuicLbConfig>,
    pub(super) pacer_config: Option<crate::egress_pacer::PacerConfig>,
    pub(super) limits: crate::limits::Limits,
    pub(super) rate_limits: crate::rate_limit::RateLimits,
    pub(super) port_u16: u16,
    pub(super) udp_send_buffer_bytes: Option<usize>,
}
pub(super) fn parse_server_opts(
    server_opts_json: &str,
    limits_json: &str,
    rate_limits_json: &str,
    debug: bool,
    port: u32,
) -> WtResult<ServerOpts> {
    let server_opts: serde_json::Value = serde_json::from_str(server_opts_json)
        .map_err(|e| invalid_argument(format!("invalid server options JSON: {e}")))?;
    if !server_opts.is_object() {
        return Err(invalid_argument("server options must be an object"));
    }
    let port_u16 = u16::try_from(port).map_err(|_| {
        invalid_argument(format!(
            "port must be an integer from 0 to 65535, got {port}"
        ))
    })?;
    let congestion_control = crate::client::parse_congestion_control(&server_opts)?;
    let enable_0rtt = bool_field(&server_opts, "enable0Rtt")?;
    // Replay-safety opt-out: surface 0-RTT sessions before the
    // handshake is confirmed. Off by default (session establishment
    // is the replayable unit).
    let allow_early_session = bool_field(&server_opts, "allowEarlySession")?;
    let early_data = crate::server_spawn::EarlyData::from_options(enable_0rtt, allow_early_session)
        .map_err(|msg| WtError::exact(format!("E_INVALID_ARGUMENT: {msg}")))?;
    // QPACK dynamic-table capacity to advertise (0 = static-only default).
    let qpack_max_table_capacity = crate::client::parse_qpack_max_table_capacity(&server_opts)?;
    let (sharing, quic_lb) = parse_bind_topology(&server_opts)?;
    let pacer_config = parse_pacer_config(&server_opts)?;
    let limits = crate::limits::Limits::from_json(limits_json).map_err(WtError::exact)?;
    let rate_limits =
        crate::rate_limit::RateLimits::from_json(rate_limits_json).map_err(WtError::exact)?;
    crate::panic_guard::set_panic_log_verbose(debug);
    if sharing != crate::server_spawn::PortSharing::Exclusive && port_u16 == 0 {
        return Err(WtError::exact(
            "E_INVALID_ARGUMENT: reusePort requires an explicit port; \
                     port 0 asks the OS for a fresh ephemeral port per instance, \
                     so nothing shares a port"
                .to_string(),
        ));
    }
    let udp_send_buffer_bytes = crate::server_udp_send_buffer_bytes();
    Ok(ServerOpts {
        congestion_control,
        early_data,
        qpack_max_table_capacity,
        sharing,
        quic_lb,
        pacer_config,
        limits,
        rate_limits,
        port_u16,
        udp_send_buffer_bytes,
    })
}

fn parse_bind_topology(
    server_opts: &serde_json::Value,
) -> WtResult<(
    crate::server_spawn::PortSharing,
    Option<crate::quic_lb::QuicLbConfig>,
)> {
    // SO_REUSEPORT on the bind socket. Kernel steering is 4-tuple
    // hashed, so this is for eBPF-steered and bench topologies, not a
    // general balancing answer (docs/OPERATIONS.md).
    let reuse_port = bool_field(server_opts, "reusePort")?;
    if reuse_port && !crate::server_spawn::reuse_port_supported() {
        return Err(WtError::exact(format!(
            "E_UNSUPPORTED_ARGUMENT: {}",
            crate::server_spawn::REUSE_PORT_UNSUPPORTED
        )));
    }
    // QUIC-LB connection IDs: this instance's server ID in the clear so
    // an L4 balancer routes by CID rather than by 4-tuple. Absent leaves
    // quinn's default CIDs (docs/OPERATIONS.md).
    let quic_lb = crate::quic_lb::parse_quic_lb_options(server_opts)
        .map_err(|msg| WtError::exact(format!("E_INVALID_ARGUMENT: {}", msg)))?;
    // CID steering for the reuseport group. Steering without reusePort
    // has no group to steer, and steering without quicLb is 100%
    // hash-fallback while looking configured — both are refused rather
    // than half-honored.
    let steering = crate::reuseport_steering::parse_steering_options(server_opts)
        .map_err(|msg| WtError::exact(format!("E_INVALID_ARGUMENT: {}", msg)))?;
    if steering.is_some() {
        if !crate::reuseport_steering::steering_supported() {
            return Err(WtError::exact(format!(
                "E_UNSUPPORTED_ARGUMENT: {}",
                crate::reuseport_steering::STEERING_UNSUPPORTED
            )));
        }
        if !reuse_port {
            return Err(WtError::exact(
                "E_INVALID_ARGUMENT: reusePortSteering requires reusePort: true".to_string(),
            ));
        }
        if quic_lb.is_none() {
            return Err(WtError::exact(
                "E_INVALID_ARGUMENT: reusePortSteering requires quicLb — \
                         without QUIC-LB CIDs every packet falls back to the \
                         kernel hash and the steering program steers nothing"
                    .to_string(),
            ));
        }
    }
    let sharing = if reuse_port {
        crate::server_spawn::PortSharing::ReusePort { steering }
    } else {
        crate::server_spawn::PortSharing::Exclusive
    };
    Ok((sharing, quic_lb))
}

fn parse_pacer_config(
    server_opts: &serde_json::Value,
) -> WtResult<Option<crate::egress_pacer::PacerConfig>> {
    // The experimental egress pacer (`egressPacer`): process-wide, so
    // the first configuration wins and a conflicting one is refused.
    // The JS facade has already validated the shape.
    // Checked here, committed only after the server exists (below), so
    // a createServer that fails cannot consume the one configuration.
    match object_field(server_opts, "egressPacer")? {
        Some(pacer) => {
            let field = |k: &str| pacer.get(k).and_then(|v| v.as_u64());
            let wanted =
                crate::egress_pacer::option_config(field("pps"), field("clump"), field("queueMs"))
                    .and_then(|cfg| crate::egress_pacer::check_config(&cfg).map(|()| cfg))
                    .map_err(|msg| WtError::exact(format!("E_INVALID_ARGUMENT: {}", msg)))?;
            Ok(Some(wanted))
        }
        None => Ok(None),
    }
}

#[cfg(test)]
#[path = "opts_tests.rs"]
mod opts_tests;

#[cfg(test)]
#[test]
fn the_addon_refuses_an_early_session_without_0rtt_as_the_facade_does() {
    let Err(refused) = parse_server_opts(r#"{"allowEarlySession":true}"#, "{}", "{}", false, 4433)
    else {
        panic!("allowEarlySession without enable0Rtt was accepted")
    };
    assert_eq!(
        refused.to_string(),
        "E_INVALID_ARGUMENT: allowEarlySession requires enable0Rtt: true"
    );
    // Refused before parse_server_opts sets the process panic verbosity, so
    // this test leaves no global state behind.
}

#[cfg(test)]
#[test]
fn steering_requires_both_reuse_port_and_quic_lb_during_native_parsing() {
    // Exercise only the native shape checks. No sockets or pinned maps are opened.
    assert_eq!(
        crate::reuseport_steering::steering_supported(),
        cfg!(target_os = "linux"),
        "steering capability must match the target OS"
    );
    let mut options = serde_json::json!({
        "reusePortSteering": {"sockArrayPinPath": "/fixture/socks", "key": 513, "attachProgPinPath": "/fixture/prog"},
        "quicLb": {"serverId": [2,1], "nonceLen":8}
    });
    if !cfg!(target_os = "linux") {
        // On non-Unix hosts even reusePort alone is unsupported. Avoid
        // masking the independent steering error with that earlier refusal.
        options["reusePort"] = serde_json::json!(cfg!(unix));
        let Err(unsupported) = parse_bind_topology(&options) else {
            panic!("steering accepted outside Linux")
        };
        assert!(
            unsupported
                .to_string()
                .starts_with("E_UNSUPPORTED_ARGUMENT: reusePortSteering requires Linux")
        );
        return;
    }
    let Err(missing_reuse) = parse_bind_topology(&options) else {
        panic!("steering without a socket group")
    };
    assert_eq!(
        missing_reuse.to_string(),
        "E_INVALID_ARGUMENT: reusePortSteering requires reusePort: true"
    );
    options["reusePort"] = serde_json::json!(true);
    let (sharing, lb) = parse_bind_topology(&options).expect("complete steering configuration");
    let crate::server_spawn::PortSharing::ReusePort { steering } = sharing else {
        panic!("reusePort parsed as an exclusive bind")
    };
    let lb = lb.expect("configured QUIC-LB");
    assert_eq!(lb.server_id(), &[2, 1]);
    assert_eq!(lb.nonce_len(), 8);
    let steering = steering.expect("configured steering");
    assert_eq!(steering.key, 513);
    assert_eq!(steering.sock_array_pin_path, "/fixture/socks");
    assert_eq!(
        steering.attach_prog_pin_path.as_deref(),
        Some("/fixture/prog")
    );
    options.as_object_mut().unwrap().remove("quicLb");
    let Err(missing_lb) = parse_bind_topology(&options) else {
        panic!("steering without a connection ID")
    };
    assert!(
        missing_lb
            .to_string()
            .starts_with("E_INVALID_ARGUMENT: reusePortSteering requires quicLb")
    );
}
