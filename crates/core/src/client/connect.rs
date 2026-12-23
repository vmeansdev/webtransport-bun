//! Client connect orchestration, pooling compatibility, and 1-RTT connection driver.

use super::deadline::ConnectDeadline;
use super::{
    ClientConfig, ClientSession, ClientSessionClosed, build_wtransport_client_config,
    connect_url_and_resolver, map_connecting_error, run_connect_0rtt,
};
use crate::client_log::{ClientLogChannel, ClientLogEvent, connect_target};
use crate::client_pool::{self, PoolKey, PoolReleaseGuard};
use crate::engine::EngineRef;
use crate::error::{WtError, WtResult};
use once_cell::sync::Lazy;
use std::sync::atomic::{AtomicU64, Ordering};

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

static CLIENT_SESSION_ID_COUNTER: AtomicU64 = AtomicU64::new(0);
static CLIENT_SESSION_ID_SEED: Lazy<u64> = Lazy::new(|| {
    use std::collections::hash_map::DefaultHasher;
    use std::hash::{Hash, Hasher};
    let mut h = DefaultHasher::new();
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos()
        .hash(&mut h);
    std::process::id().hash(&mut h);
    // Mix in a client-specific discriminator so client and server seeds differ
    "client".hash(&mut h);
    h.finish()
});

/// The pool entry a connect may share: every option applied at endpoint
/// creation, with the congestion controller as parsed.
pub(super) fn pool_key(parsed: &url::Url, o: &ClientConfig) -> PoolKey {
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
            o.timeouts.idle_ms,
            o.timeouts.keep_alive_ms,
            o.qpack_max_table_capacity,
            &o.limits,
        ),
    }
}

async fn connect_pooled(
    engine: &EngineRef,
    id: String,
    o: &ClientConfig,
    target: super::resolver::ConnectTarget,
    deadline: &ConnectDeadline,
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

    let (conn, release_guard, _was_hit) = engine
        .client_pool
        .acquire_connect(pool_key, &connect_url, deadline, create_endpoint)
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

pub(super) async fn run_connect(
    engine: &EngineRef,
    url: &str,
    o: &ClientConfig,
) -> ConnectResult<RunConnectResult> {
    o.validate()?;
    let deadline = ConnectDeadline::start(o.timeouts.handshake_ms);
    // Before the trust store: its first read can outlast a short handshake
    // timeout, which would then hide an invalid URL or serverName.
    let target =
        connect_url_and_resolver(url, o.server_name.as_deref()).map_err(WtError::from_wire)?;
    deadline
        .bound(super::tls::preload_platform_roots(
            o.trust.insecure_skip_verify(),
        ))
        .await
        .map_err(|elapsed| deadline.expired(elapsed))?
        .map_err(|e| WtError::foreign(e.to_string()))?;

    let id = format!(
        "client-{:016x}",
        CLIENT_SESSION_ID_COUNTER.fetch_add(1, Ordering::Relaxed) ^ *CLIENT_SESSION_ID_SEED
    );

    if o.allow_pooling {
        return connect_pooled(engine, id, o, target, &deadline).await;
    }
    let super::resolver::ConnectTarget {
        connect_url,
        resolver: custom_resolver,
        destination_ip,
        ..
    } = target;

    if o.enable_0rtt {
        return run_connect_0rtt(
            engine,
            id,
            &connect_url,
            custom_resolver,
            destination_ip,
            &o.transport(),
            &deadline,
        )
        .await;
    }

    let mut config = build_wtransport_client_config(&o.transport(), destination_ip)?;

    if let Some(resolver) = custom_resolver {
        config.set_dns_resolver(resolver);
    }

    let endpoint =
        wtransport::Endpoint::client(config).map_err(|e| WtError::foreign(e.to_string()))?;
    let conn = deadline
        .bound(endpoint.connect(&connect_url))
        .await
        .map_err(|elapsed| deadline.expired(elapsed))?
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

impl ClientSession {
    /// Connect and start the session. `on_closed` runs once, when the session
    /// ends. The log hears of a connect that failed.
    ///
    /// Fails by itself once the handshake timeout has passed. Dropping it at
    /// any point cancels the connect: a connection still being made goes, and
    /// a session already made closes with code 0, like any session whose last
    /// handle is dropped.
    pub async fn connect(
        engine: &EngineRef,
        url: &str,
        config: WtResult<&ClientConfig>,
        limits: crate::limits::Limits,
        log: Option<ClientLogChannel>,
        on_closed: impl FnOnce(ClientSessionClosed) + Send + 'static,
    ) -> WtResult<Self> {
        engine.start_client_runtime()?;
        let connected = match config {
            Ok(config) => run_connect(engine, url, config).await,
            Err(refusal) => Err(refusal),
        };
        match connected {
            Ok(connected) => Ok(Self::spawn_session_task(
                engine,
                connected,
                on_closed,
                limits.backpressure_timeout_ms,
                limits,
                log,
            )),
            Err(error) => {
                if let Some(log) = &log {
                    log.for_connect(&connect_target(url))
                        .emit(ClientLogEvent::ConnectFailed {
                            message: &error.to_string(),
                        });
                }
                Err(error)
            }
        }
    }
}
