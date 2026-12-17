//! Client limits, QPACK, congestion control, and QUIC/wtransport config builders.

use super::client_bind_config;
use super::tls::{build_client_tls_config, build_root_cert_store};
use std::sync::Arc;

pub(super) fn parse_client_limits(
    opts_json: &str,
) -> std::result::Result<crate::limits::Limits, String> {
    let parsed: serde_json::Value = serde_json::from_str(opts_json)
        .map_err(|e| format!("E_INTERNAL: invalid client options JSON: {}", e))?;
    if let Some(limits) = parsed.get("limits") {
        let s = serde_json::to_string(limits)
            .map_err(|e| format!("E_INTERNAL: invalid limits payload: {}", e))?;
        crate::limits::Limits::from_json(&s)
    } else {
        Ok(crate::limits::Limits::default())
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum CongestionControlMode {
    Default,
    Throughput,
    LowLatency,
}

pub(crate) fn parse_congestion_control(
    opts: &serde_json::Value,
) -> std::result::Result<CongestionControlMode, String> {
    match opts
        .get("congestionControl")
        .and_then(|v| v.as_str())
        .unwrap_or("default")
    {
        "default" => Ok(CongestionControlMode::Default),
        "throughput" => Ok(CongestionControlMode::Throughput),
        "low-latency" => Ok(CongestionControlMode::LowLatency),
        other => Err(format!(
            "E_INTERNAL: congestionControl must be \"default\", \"throughput\", or \"low-latency\", got \"{}\"",
            other
        )),
    }
}

/// Hard cap on the advertised QPACK dynamic-table capacity, mirroring the
/// fork's `MAX_QPACK_TABLE_CAPACITY` (64 KiB). We clamp here too so a bogus
/// option never reaches the builder.
pub(crate) const MAX_QPACK_TABLE_CAPACITY: u64 = 65_536;

/// Capacity the `enableDynamicQpack` boolean preset expands to. Deliberately
/// diverges from the wasm backend's blocked-streams default: native never
/// advertises blocked_streams > 0 (the fork hardcodes it to 0), so the preset
/// is capacity-only.
pub(crate) const QPACK_DYNAMIC_PRESET_CAPACITY: u64 = 4096;

/// Resolve the QPACK dynamic-table capacity to advertise from server/client
/// options. `qpackMaxTableCapacity` (a number) wins when present — including an
/// explicit `0` to force static-only — otherwise the `enableDynamicQpack`
/// boolean expands to the preset. Absent both, the result is `0` (static-only,
/// unchanged wire behavior). The value is clamped to
/// [`MAX_QPACK_TABLE_CAPACITY`]. `qpackBlockedStreams` is intentionally not a
/// settable option: the fork always advertises zero.
///
/// The public facade rejects null. At the internal JSON boundary null
/// means omitted. Any other supplied value must be a nonnegative integer
/// so a malformed request cannot silently select the dynamic preset.
pub(crate) fn parse_qpack_max_table_capacity(
    opts: &serde_json::Value,
) -> std::result::Result<u64, String> {
    match opts.get("qpackMaxTableCapacity") {
        Some(serde_json::Value::Null) | None => {}
        Some(value) => {
            let n = value.as_u64().ok_or_else(|| {
                "E_INVALID_ARGUMENT: qpackMaxTableCapacity must be a non-negative integer"
                    .to_string()
            })?;
            return Ok(n.min(MAX_QPACK_TABLE_CAPACITY));
        }
    }

    if opts
        .get("enableDynamicQpack")
        .and_then(|v| v.as_bool())
        .unwrap_or(false)
    {
        return Ok(QPACK_DYNAMIC_PRESET_CAPACITY);
    }

    Ok(0)
}

/// Default client idle timeout. quinn's default is `None` (never), which leaves
/// a client on a dead path (NAT rebind, network drop, server power loss) hung
/// forever with `closed` never resolving. A bounded default guarantees liveness.
pub const DEFAULT_CLIENT_IDLE_TIMEOUT_MS: u64 = 30_000;

pub(crate) fn apply_congestion_controller(
    config: &mut wtransport::config::QuicTransportConfig,
    mode: CongestionControlMode,
) {
    let factory: Arc<dyn wtransport::quinn::congestion::ControllerFactory + Send + Sync + 'static> =
        match mode {
            CongestionControlMode::Default => {
                Arc::new(wtransport::quinn::congestion::CubicConfig::default())
            }
            CongestionControlMode::Throughput => {
                Arc::new(wtransport::quinn::congestion::BbrConfig::default())
            }
            CongestionControlMode::LowLatency => {
                Arc::new(wtransport::quinn::congestion::NewRenoConfig::default())
            }
        };
    config.congestion_controller_factory(factory);
}

/// Keep-alive interval that actually reaches quinn: clamped to idle/2, and 0
/// when there is no idle timeout (keep-alive is only configured under one).
pub(crate) fn effective_keep_alive_ms(idle_timeout_ms: u64, keep_alive_interval_ms: u64) -> u64 {
    if idle_timeout_ms == 0 {
        0
    } else {
        keep_alive_interval_ms.min(idle_timeout_ms / 2)
    }
}

pub(super) fn build_quic_transport_config(
    mode: CongestionControlMode,
    idle_timeout_ms: u64,
    keep_alive_interval_ms: u64,
    limits: &crate::limits::Limits,
) -> wtransport::config::QuicTransportConfig {
    let mut config = wtransport::config::QuicTransportConfig::default();
    let memory_policy = crate::transport_memory::TransportMemoryPolicy::from_limits(limits)
        .with_h1b_datagram_buffers(limits);
    // Same alignment as the server: the peer may open at most the configured
    // caps, plus 16 streams of headroom for H3 control/QPACK streams.
    let clamp_varint = |n: u64| {
        wtransport::quinn::VarInt::from_u64(n.min(wtransport::quinn::VarInt::MAX.into_inner()))
            .unwrap_or(wtransport::quinn::VarInt::MAX)
    };
    config.max_concurrent_bidi_streams(clamp_varint(crate::limits::quinn_stream_cap(
        limits.max_streams_per_session_bidi,
    )));
    config.max_concurrent_uni_streams(clamp_varint(crate::limits::quinn_stream_cap(
        limits.max_streams_per_session_uni,
    )));
    memory_policy.apply_flow_control(&mut config);
    memory_policy.apply_datagram_buffers(&mut config);
    apply_congestion_controller(&mut config, mode);

    // Liveness: bound how long a silent (possibly dead) connection lingers, and
    // send keep-alive pings so a live-but-quiet connection is not idle-killed.
    // `idle_timeout_ms == 0` is below the public floor and leaves quinn's 30s default intact.
    if idle_timeout_ms > 0 {
        match wtransport::quinn::IdleTimeout::try_from(std::time::Duration::from_millis(
            idle_timeout_ms,
        )) {
            Ok(timeout) => {
                config.max_idle_timeout(Some(timeout));
            }
            // Out of range: fall back to no idle timeout rather than panicking.
            Err(_) => {
                config.max_idle_timeout(None);
            }
        }
        // Keep-alive must stay strictly below the idle timeout, or a quiet but
        // live connection gets idle-killed before a ping can refresh it. Clamp
        // to at most idle/2 (tolerates one lost ping) regardless of the caller's
        // value; 0 (after clamping) disables keep-alive, still bounded by idle.
        let keep_alive_ms = effective_keep_alive_ms(idle_timeout_ms, keep_alive_interval_ms);
        if keep_alive_ms > 0 {
            config.keep_alive_interval(Some(std::time::Duration::from_millis(keep_alive_ms)));
        }
    }
    config
}

#[cfg(test)]
pub(crate) fn congestion_controller_label(mode: CongestionControlMode) -> &'static str {
    match mode {
        CongestionControlMode::Default => "cubic",
        CongestionControlMode::Throughput => "bbr",
        CongestionControlMode::LowLatency => "new_reno",
    }
}

/// Build a fresh rustls client TLS config from trust inputs. For 0-RTT
/// connects, do NOT call this per connect — resumption requires one shared
/// config per identity (see `zero_rtt::shared_tls_for_identity`).
pub(crate) fn build_client_tls_parts(
    insecure_skip_verify: bool,
    ca_pem: Option<&str>,
    pinned_hashes: &[[u8; 32]],
) -> std::result::Result<rustls::ClientConfig, String> {
    if insecure_skip_verify {
        build_client_tls_config(Arc::new(rustls::RootCertStore::empty()), true, &[])
    } else if ca_pem.is_some() || !pinned_hashes.is_empty() {
        let root_store = build_root_cert_store(ca_pem)?;
        build_client_tls_config(root_store, false, pinned_hashes)
    } else {
        let root_store = build_root_cert_store(None)?;
        build_client_tls_config(root_store, false, &[])
    }
}

/// The trust and transport settings a client endpoint is built from.
#[derive(Clone, Copy)]
pub(super) struct ClientTransportOptions<'a> {
    pub(super) insecure_skip_verify: bool,
    pub(super) ca_pem: Option<&'a str>,
    pub(super) pinned_hashes: &'a [[u8; 32]],
    pub(super) congestion_control: CongestionControlMode,
    pub(super) idle_timeout_ms: u64,
    pub(super) keep_alive_interval_ms: u64,
    pub(super) qpack_max_table_capacity: u64,
    pub(super) limits: &'a crate::limits::Limits,
}

#[cfg(test)]
impl<'a> ClientTransportOptions<'a> {
    /// Accept-any trust with the loopback tests' timeouts.
    pub(super) fn insecure_loopback(limits: &'a crate::limits::Limits) -> Self {
        Self {
            insecure_skip_verify: true,
            ca_pem: None,
            pinned_hashes: &[],
            congestion_control: CongestionControlMode::Default,
            idle_timeout_ms: 60_000,
            keep_alive_interval_ms: 10_000,
            qpack_max_table_capacity: 0,
            limits,
        }
    }
}

pub(super) fn build_wtransport_client_config(
    options: &ClientTransportOptions<'_>,
    destination: Option<std::net::IpAddr>,
) -> std::result::Result<wtransport::ClientConfig, Box<dyn std::error::Error + Send + Sync>> {
    let ClientTransportOptions {
        insecure_skip_verify,
        ca_pem,
        pinned_hashes,
        congestion_control,
        idle_timeout_ms,
        keep_alive_interval_ms,
        qpack_max_table_capacity,
        limits,
    } = *options;
    let transport_config = build_quic_transport_config(
        congestion_control,
        idle_timeout_ms,
        keep_alive_interval_ms,
        limits,
    );

    let tls_config = build_client_tls_parts(insecure_skip_verify, ca_pem, pinned_hashes)
        .map_err(std::io::Error::other)?;
    Ok(wtransport::ClientConfig::builder()
        .with_bind_config(client_bind_config(destination))
        .with_custom_tls_and_transport(tls_config, transport_config)
        .qpack_max_table_capacity(qpack_max_table_capacity)
        .build())
}

/// Insecure client config for Rust loopback coverage tests only.
#[cfg(test)]
pub(crate) fn insecure_loopback_client_config(
) -> std::result::Result<wtransport::ClientConfig, Box<dyn std::error::Error + Send + Sync>> {
    build_wtransport_client_config(
        &ClientTransportOptions::insecure_loopback(&crate::limits::Limits::default()),
        Some("127.0.0.1".parse().expect("loopback")),
    )
}

/// `min(configured, path)`; the configured cap alone while the path maximum is
/// unknown (or datagrams are unsupported by the peer).
pub(super) fn effective_max_datagram_size(configured: usize, path: Option<usize>) -> u32 {
    let effective = path.map_or(configured, |p| p.min(configured));
    u32::try_from(effective).unwrap_or(u32::MAX)
}

/// Option combinations pooling cannot honor. The TypeScript layer refuses
/// them first with the same codes; this keeps the addon from accepting them
/// when called directly.
pub(super) fn check_pooling_compatibility(
    allow_pooling: bool,
    has_pinned_hashes: bool,
    enable_0rtt: bool,
) -> std::result::Result<(), &'static str> {
    if !allow_pooling {
        return Ok(());
    }
    if has_pinned_hashes {
        return Err(
            "E_UNSUPPORTED_ARGUMENT: serverCertificateHashes cannot be used with allowPooling=true",
        );
    }
    // Pooling reuses live connections; 0-RTT is about new-connection latency
    // and its has0Rtt/accepted0Rtt reporting is per-handshake. Combining the
    // two would silently report nothing, so reject loudly instead.
    if enable_0rtt {
        return Err("E_UNSUPPORTED_ARGUMENT: enable0Rtt cannot be used with allowPooling=true");
    }
    Ok(())
}
