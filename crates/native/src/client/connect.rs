//! Client connect orchestration, pooling compatibility, and 1-RTT connection driver.

use super::{
    build_wtransport_client_config, connect_destination_ip, connect_url_and_resolver,
    map_connecting_error, parse_client_limits, parse_congestion_control,
    parse_qpack_max_table_capacity, parse_server_certificate_hashes, run_connect_0rtt, CLIENT_POOL,
    CLIENT_SESSION_ID_COUNTER, CLIENT_SESSION_ID_SEED, DEFAULT_CLIENT_IDLE_TIMEOUT_MS,
    DEFAULT_HANDSHAKE_TIMEOUT_MS,
};
use crate::client_pool::{self, PoolKey, PoolReleaseGuard};
use std::sync::atomic::Ordering;

pub type RunConnectResult = (
    String,
    String,
    u32,
    wtransport::Connection,
    Option<PoolReleaseGuard>,
    Option<crate::zero_rtt::ZeroRttHandleState>,
);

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

type ConnectResult<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;

struct ConnectOptions {
    opts: serde_json::Value,
    client_limits: crate::limits::Limits,
    insecure_skip_verify: bool,
    ca_pem: Option<String>,
    server_name: Option<String>,
    pinned_hashes: Vec<[u8; 32]>,
    allow_pooling: bool,
    require_unreliable: bool,
    enable_0rtt: bool,
    qpack_max_table_capacity: u64,
    handshake_timeout_ms: u64,
    idle_timeout_ms: u64,
    keep_alive_interval_ms: u64,
    congestion_control: super::CongestionControlMode,
}

fn parse_connect_options(opts_json: &str) -> ConnectResult<ConnectOptions> {
    let opts = serde_json::from_str::<serde_json::Value>(opts_json).unwrap_or_default();
    let client_limits = parse_client_limits(opts_json).map_err(std::io::Error::other)?;

    let tls_opts = opts.get("tls");
    let insecure_skip_verify = tls_opts
        .and_then(|t| t.get("insecureSkipVerify")?.as_bool())
        .unwrap_or(false);

    let ca_pem = tls_opts
        .and_then(|t| t.get("caPem")?.as_str())
        .filter(|s| !s.is_empty());

    let server_name = tls_opts
        .and_then(|t| t.get("serverName")?.as_str())
        .filter(|s| !s.is_empty());
    let pinned_hashes = parse_server_certificate_hashes(&opts).map_err(std::io::Error::other)?;

    let allow_pooling = opts
        .get("allowPooling")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let require_unreliable = opts
        .get("requireUnreliable")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);

    let enable_0rtt = opts
        .get("enable0Rtt")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    check_pooling_compatibility(allow_pooling, !pinned_hashes.is_empty(), enable_0rtt)
        .map_err(std::io::Error::other)?;

    // QPACK dynamic-table capacity to advertise (0 = static-only, the default).
    let qpack_max_table_capacity =
        parse_qpack_max_table_capacity(&opts).map_err(napi::Error::from_reason)?;

    let handshake_timeout_ms = opts
        .get("limits")
        .and_then(|l| l.get("handshakeTimeoutMs")?.as_u64())
        .unwrap_or(DEFAULT_HANDSHAKE_TIMEOUT_MS);
    let idle_timeout_ms = opts
        .get("limits")
        .and_then(|l| l.get("idleTimeoutMs")?.as_u64())
        .unwrap_or(DEFAULT_CLIENT_IDLE_TIMEOUT_MS);
    // Keep-alive interval defaults to idle/3 so a live-but-quiet connection
    // survives (up to two lost pings) while a dead path still times out.
    let keep_alive_interval_ms = opts
        .get("limits")
        .and_then(|l| l.get("keepAliveIntervalMs")?.as_u64())
        .unwrap_or(idle_timeout_ms / 3);
    let congestion_control = parse_congestion_control(&opts).map_err(std::io::Error::other)?;
    let ca_pem = ca_pem.map(String::from);
    let server_name = server_name.map(String::from);
    Ok(ConnectOptions {
        opts,
        client_limits,
        insecure_skip_verify,
        ca_pem,
        server_name,
        pinned_hashes,
        allow_pooling,
        require_unreliable,
        enable_0rtt,
        qpack_max_table_capacity,
        handshake_timeout_ms,
        idle_timeout_ms,
        keep_alive_interval_ms,
        congestion_control,
    })
}

async fn connect_pooled(
    url: &str,
    id: String,
    o: &ConnectOptions,
    connect_url: &str,
    custom_resolver: Option<super::resolver::StaticSocketResolver>,
    destination_ip: Option<std::net::IpAddr>,
) -> ConnectResult<RunConnectResult> {
    let ConnectOptions {
        opts,
        client_limits,
        insecure_skip_verify,
        pinned_hashes,
        require_unreliable,
        qpack_max_table_capacity,
        handshake_timeout_ms,
        idle_timeout_ms,
        keep_alive_interval_ms,
        congestion_control,
        ..
    } = o;
    let (insecure_skip_verify, require_unreliable) = (*insecure_skip_verify, *require_unreliable);
    let (qpack_max_table_capacity, handshake_timeout_ms) =
        (*qpack_max_table_capacity, *handshake_timeout_ms);
    let (idle_timeout_ms, keep_alive_interval_ms) = (*idle_timeout_ms, *keep_alive_interval_ms);
    let congestion_control = *congestion_control;
    let ca_pem = o.ca_pem.as_deref();
    let server_name = o.server_name.as_deref();
    let parsed =
        url::Url::parse(url).map_err(|e| format!("E_INVALID_ARGUMENT: invalid URL: {}", e))?;
    let pool_key = PoolKey {
        scheme: parsed.scheme().to_string(),
        host: parsed.host_str().unwrap_or("").to_string(),
        port: parsed.port().unwrap_or(443),
        sni: server_name.map(String::from),
        insecure_skip_verify,
        has_pinned_hashes: !pinned_hashes.is_empty(),
        ca_pem_fingerprint: client_pool::ca_pem_fingerprint(ca_pem),
        require_unreliable,
        congestion: opts
            .get("congestionControl")
            .and_then(|v| v.as_str())
            .unwrap_or("default")
            .to_string(),
        shape: client_pool::EndpointShape::new(
            idle_timeout_ms,
            keep_alive_interval_ms,
            qpack_max_table_capacity,
            client_limits,
        ),
    };
    let ca_pem_owned = ca_pem.map(String::from);
    let pinned_hashes_clone = pinned_hashes.clone();
    let client_limits_for_endpoint = client_limits.clone();
    let create_endpoint = move || {
        let mut config = build_wtransport_client_config(
            insecure_skip_verify,
            ca_pem_owned.as_deref(),
            pinned_hashes_clone.as_slice(),
            congestion_control,
            idle_timeout_ms,
            keep_alive_interval_ms,
            qpack_max_table_capacity,
            &client_limits_for_endpoint,
            destination_ip,
        )?;
        if let Some(resolver) = custom_resolver {
            config.set_dns_resolver(resolver);
        }
        wtransport::Endpoint::client(config).map_err(|e| e.into())
    };

    let (conn, release_guard, _was_hit) = CLIENT_POOL
        .acquire_connect(pool_key, connect_url, handshake_timeout_ms, create_endpoint)
        .await?;

    let addr = conn.remote_address();
    let peer_ip = addr.ip().to_string();
    let peer_port = addr.port() as u32;
    Ok((id, peer_ip, peer_port, conn, Some(release_guard), None))
}

pub(super) async fn run_connect(url: &str, opts_json: String) -> ConnectResult<RunConnectResult> {
    let o = parse_connect_options(&opts_json)?;
    let ca_pem = o.ca_pem.as_deref();
    let server_name = o.server_name.as_deref();

    let (connect_url, custom_resolver) =
        connect_url_and_resolver(url, server_name).map_err(std::io::Error::other)?;
    let destination_ip = connect_destination_ip(&connect_url, custom_resolver.as_ref());

    let id = format!(
        "client-{:016x}",
        CLIENT_SESSION_ID_COUNTER.fetch_add(1, Ordering::Relaxed) ^ *CLIENT_SESSION_ID_SEED
    );

    if o.allow_pooling {
        return connect_pooled(url, id, &o, &connect_url, custom_resolver, destination_ip).await;
    }

    if o.enable_0rtt {
        return run_connect_0rtt(
            id,
            &connect_url,
            custom_resolver,
            o.insecure_skip_verify,
            ca_pem,
            o.pinned_hashes.as_slice(),
            server_name,
            o.congestion_control,
            o.idle_timeout_ms,
            o.keep_alive_interval_ms,
            o.handshake_timeout_ms,
            o.qpack_max_table_capacity,
            &o.client_limits,
        )
        .await;
    }

    let mut config = build_wtransport_client_config(
        o.insecure_skip_verify,
        ca_pem,
        o.pinned_hashes.as_slice(),
        o.congestion_control,
        o.idle_timeout_ms,
        o.keep_alive_interval_ms,
        o.qpack_max_table_capacity,
        &o.client_limits,
        destination_ip,
    )?;

    if let Some(resolver) = custom_resolver {
        config.set_dns_resolver(resolver);
    }

    let endpoint = wtransport::Endpoint::client(config)?;
    let conn = tokio::time::timeout(
        tokio::time::Duration::from_millis(o.handshake_timeout_ms),
        endpoint.connect(&connect_url),
    )
    .await
    .map_err(|_| "E_HANDSHAKE_TIMEOUT")?
    .map_err(map_connecting_error)?;

    let addr = conn.remote_address();
    let peer_ip = addr.ip().to_string();
    let peer_port = addr.port() as u32;

    Ok((id, peer_ip, peer_port, conn, None, None))
}
