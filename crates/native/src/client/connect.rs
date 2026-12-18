//! Client connect orchestration, pooling compatibility, and 1-RTT connection driver.

use super::{
    build_wtransport_client_config, check_pooling_compatibility, connect_destination_ip,
    connect_url_and_resolver, map_connecting_error, parse_congestion_control,
    parse_qpack_max_table_capacity, parse_server_certificate_hashes, run_connect_0rtt, CLIENT_POOL,
    CLIENT_SESSION_ID_COUNTER, CLIENT_SESSION_ID_SEED, DEFAULT_CLIENT_IDLE_TIMEOUT_MS,
    DEFAULT_HANDSHAKE_TIMEOUT_MS,
};
use crate::client_pool::{self, PoolKey, PoolReleaseGuard};
use crate::error::{WtCode, WtError};
use std::sync::atomic::Ordering;

/// An established client connection, ready for its session task.
pub struct ConnectedSession {
    pub id: String,
    pub peer_ip: String,
    pub peer_port: u32,
    pub conn: wtransport::Connection,
    /// The endpoint this connection owns; `None` when a pool owns it.
    pub endpoint: Option<std::sync::Arc<super::ClientEndpoint>>,
    pub release_guard: Option<PoolReleaseGuard>,
    pub zero_rtt: Option<crate::zero_rtt::ZeroRttHandleState>,
}

pub type RunConnectResult = ConnectedSession;

type ConnectResult<T> = std::result::Result<T, WtError>;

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

impl ConnectOptions {
    fn transport(&self) -> super::config::ClientTransportOptions<'_> {
        super::config::ClientTransportOptions {
            insecure_skip_verify: self.insecure_skip_verify,
            ca_pem: self.ca_pem.as_deref(),
            pinned_hashes: &self.pinned_hashes,
            congestion_control: self.congestion_control,
            idle_timeout_ms: self.idle_timeout_ms,
            keep_alive_interval_ms: self.keep_alive_interval_ms,
            qpack_max_table_capacity: self.qpack_max_table_capacity,
            limits: &self.client_limits,
        }
    }
}

fn parse_connect_options(
    opts: serde_json::Value,
    client_limits: crate::limits::Limits,
) -> ConnectResult<ConnectOptions> {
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
    let pinned_hashes = parse_server_certificate_hashes(&opts).map_err(WtError::from_wire)?;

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
        .map_err(|text| WtError::from_wire(text.to_string()))?;

    // QPACK dynamic-table capacity to advertise (0 = static-only, the default).
    let qpack_max_table_capacity =
        parse_qpack_max_table_capacity(&opts).map_err(WtError::from_wire)?;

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
    let congestion_control = parse_congestion_control(&opts).map_err(WtError::from_wire)?;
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
    let parsed = url::Url::parse(url)
        .map_err(|e| WtError::new(WtCode::EInvalidArgument, format!("invalid URL: {e}")))?;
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
        let options = super::config::ClientTransportOptions {
            insecure_skip_verify,
            ca_pem: ca_pem_owned.as_deref(),
            pinned_hashes: &pinned_hashes_clone,
            congestion_control,
            idle_timeout_ms,
            keep_alive_interval_ms,
            qpack_max_table_capacity,
            limits: &client_limits_for_endpoint,
        };
        let mut config = build_wtransport_client_config(&options, destination_ip)?;
        if let Some(resolver) = custom_resolver {
            config.set_dns_resolver(resolver);
        }
        wtransport::Endpoint::client(config).map_err(|e| WtError::foreign(e.to_string()))
    };

    let (conn, release_guard, _was_hit) = CLIENT_POOL
        .acquire_connect(pool_key, connect_url, handshake_timeout_ms, create_endpoint)
        .await?;

    let addr = conn.remote_address();
    let peer_ip = addr.ip().to_string();
    let peer_port = addr.port() as u32;
    Ok(ConnectedSession {
        id,
        peer_ip,
        peer_port,
        conn,
        endpoint: None,
        release_guard: Some(release_guard),
        zero_rtt: None,
    })
}

/// `opts` and `client_limits` were parsed and validated by the caller, which
/// throws on those synchronously; every other option error comes back here.
pub(super) async fn run_connect(
    url: &str,
    opts: serde_json::Value,
    client_limits: crate::limits::Limits,
) -> ConnectResult<RunConnectResult> {
    let o = parse_connect_options(opts, client_limits)?;
    super::tls::preload_platform_roots(o.insecure_skip_verify)
        .await
        .map_err(|e| WtError::foreign(e.to_string()))?;
    let server_name = o.server_name.as_deref();

    let (connect_url, custom_resolver) =
        connect_url_and_resolver(url, server_name).map_err(WtError::from_wire)?;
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
            &o.transport(),
            o.handshake_timeout_ms,
        )
        .await;
    }

    let mut config = build_wtransport_client_config(&o.transport(), destination_ip)?;

    if let Some(resolver) = custom_resolver {
        config.set_dns_resolver(resolver);
    }

    let endpoint =
        wtransport::Endpoint::client(config).map_err(|e| WtError::foreign(e.to_string()))?;
    let conn = tokio::time::timeout(
        tokio::time::Duration::from_millis(o.handshake_timeout_ms),
        endpoint.connect(&connect_url),
    )
    .await
    .map_err(|_| WtError::bare(WtCode::EHandshakeTimeout))?
    .map_err(map_connecting_error)?;

    let addr = conn.remote_address();
    let peer_ip = addr.ip().to_string();
    let peer_port = addr.port() as u32;

    Ok(ConnectedSession {
        id,
        peer_ip,
        peer_port,
        conn,
        endpoint: Some(std::sync::Arc::new(endpoint)),
        release_guard: None,
        zero_rtt: None,
    })
}
