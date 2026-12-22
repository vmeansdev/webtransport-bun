//! Client connect orchestration, pooling compatibility, and 1-RTT connection driver.

use super::{
    CLIENT_POOL, CLIENT_SESSION_ID_COUNTER, CLIENT_SESSION_ID_SEED, ClientLimits,
    build_wtransport_client_config, check_pooling_compatibility, connect_url_and_resolver,
    map_connecting_error, parse_congestion_control, parse_qpack_max_table_capacity,
    run_connect_0rtt,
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
    client_limits: crate::limits::Limits,
    trust: super::ClientTrust,
    server_name: Option<String>,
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
            insecure_skip_verify: self.trust.insecure_skip_verify(),
            ca_pem: self.trust.ca_pem(),
            pinned_hashes: self.trust.pinned_hashes(),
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
    client: ClientLimits,
) -> ConnectResult<ConnectOptions> {
    let trust = super::parse_client_trust(&opts)?;
    let server_name = opts
        .get("tls")
        .and_then(|t| t.get("serverName")?.as_str())
        .filter(|s| !s.is_empty());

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
    check_pooling_compatibility(
        allow_pooling,
        !trust.pinned_hashes().is_empty(),
        enable_0rtt,
    )
    .map_err(|text| WtError::from_wire(text.to_string()))?;

    // QPACK dynamic-table capacity to advertise (0 = static-only, the default).
    let qpack_max_table_capacity =
        parse_qpack_max_table_capacity(&opts).map_err(WtError::from_wire)?;

    let ClientLimits {
        limits: client_limits,
        timeouts,
    } = client;
    let congestion_control = parse_congestion_control(&opts)?;
    let server_name = server_name.map(String::from);
    Ok(ConnectOptions {
        client_limits,
        trust,
        server_name,
        allow_pooling,
        require_unreliable,
        enable_0rtt,
        qpack_max_table_capacity,
        handshake_timeout_ms: timeouts.handshake_ms,
        idle_timeout_ms: timeouts.idle_ms,
        keep_alive_interval_ms: timeouts.keep_alive_ms,
        congestion_control,
    })
}

/// The pool entry a connect may share: every option applied at endpoint
/// creation, with the congestion controller as parsed.
fn pool_key(parsed: &url::Url, o: &ConnectOptions) -> PoolKey {
    PoolKey {
        scheme: parsed.scheme().to_string(),
        host: parsed.host_str().unwrap_or("").to_string(),
        port: parsed.port().unwrap_or(443),
        sni: o.server_name.clone(),
        insecure_skip_verify: o.trust.insecure_skip_verify(),
        has_pinned_hashes: !o.trust.pinned_hashes().is_empty(),
        ca_pem_fingerprint: client_pool::ca_pem_fingerprint(o.trust.ca_pem()),
        require_unreliable: o.require_unreliable,
        congestion: o.congestion_control,
        shape: client_pool::EndpointShape::new(
            o.idle_timeout_ms,
            o.keep_alive_interval_ms,
            o.qpack_max_table_capacity,
            &o.client_limits,
        ),
    }
}

/// [`pool_key`] for a connect's options JSON, for tests.
#[cfg(test)]
pub(super) fn pool_key_for(url: &str, opts: serde_json::Value) -> PoolKey {
    let client = super::parse_client_limits(&opts).expect("valid limits");
    let o = parse_connect_options(opts, client).expect("valid options");
    pool_key(&url::Url::parse(url).expect("valid URL"), &o)
}

async fn connect_pooled(
    id: String,
    o: &ConnectOptions,
    target: super::resolver::ConnectTarget,
) -> ConnectResult<RunConnectResult> {
    let pool_key = pool_key(&target.url, o);
    let super::resolver::ConnectTarget {
        connect_url,
        resolver: custom_resolver,
        destination_ip,
        ..
    } = target;
    // The pool calls this at most once, synchronously and before its first
    // await, so it can borrow the options instead of cloning them.
    let options = o.transport();
    let create_endpoint = move || {
        let mut config = build_wtransport_client_config(&options, destination_ip)?;
        if let Some(resolver) = custom_resolver {
            config.set_dns_resolver(resolver);
        }
        wtransport::Endpoint::client(config).map_err(|e| WtError::foreign(e.to_string()))
    };

    let (conn, release_guard, _was_hit) = CLIENT_POOL
        .acquire_connect(
            pool_key,
            &connect_url,
            o.handshake_timeout_ms,
            create_endpoint,
        )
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

/// `opts` and `client` were parsed and validated by the caller, which
/// throws on those synchronously; every other option error comes back here.
pub(super) async fn run_connect(
    url: &str,
    opts: serde_json::Value,
    client: ClientLimits,
) -> ConnectResult<RunConnectResult> {
    let o = parse_connect_options(opts, client)?;
    // Before the trust store: its first read can outlast a short handshake
    // timeout, which would then hide an invalid URL or serverName.
    let target =
        connect_url_and_resolver(url, o.server_name.as_deref()).map_err(WtError::from_wire)?;
    super::tls::preload_platform_roots(o.trust.insecure_skip_verify())
        .await
        .map_err(|e| WtError::foreign(e.to_string()))?;

    let id = format!(
        "client-{:016x}",
        CLIENT_SESSION_ID_COUNTER.fetch_add(1, Ordering::Relaxed) ^ *CLIENT_SESSION_ID_SEED
    );

    if o.allow_pooling {
        return connect_pooled(id, &o, target).await;
    }
    let super::resolver::ConnectTarget {
        connect_url,
        resolver: custom_resolver,
        destination_ip,
        ..
    } = target;

    if o.enable_0rtt {
        return run_connect_0rtt(
            id,
            &connect_url,
            custom_resolver,
            destination_ip,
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
