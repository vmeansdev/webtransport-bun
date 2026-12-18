//! Client 0-RTT early-data connect driver.

use super::resolver::StaticSocketResolver;
use super::{
    RunConnectResult, build_quic_transport_config, client_bind_config, connect_destination_ip,
    map_connecting_error,
};
use crate::CLIENT_RUNTIME;
use crate::error::{WtCode, WtError};
use std::sync::Arc;

/// 0-RTT connect path. Differs from the plain path in exactly two ways bound
/// by the fork's contract: the TLS config comes from the per-identity shared
/// cache (rustls resumes only under the SAME verifier Arc — a fresh config
/// per connect would silently never resume), and `connect_0rtt` is used so a
/// resumed session request rides in the first flight.
///
/// Timeout audit (0-RTT changes what "connected" means): `handshakeTimeoutMs`
/// still bounds `connect_0rtt`, which resolves when the session request is
/// answered — possibly BEFORE the TLS handshake completes. The remaining
/// confirmation is tracked by a watcher task whose future resolves at
/// handshake completion or connection loss, both bounded by the idle timeout,
/// so no timer waits on a weaker event than it did before.
pub(super) async fn run_connect_0rtt(
    id: String,
    connect_url: &str,
    custom_resolver: Option<StaticSocketResolver>,
    options: &super::config::ClientTransportOptions<'_>,
    handshake_timeout_ms: u64,
) -> std::result::Result<RunConnectResult, WtError> {
    let super::config::ClientTransportOptions {
        insecure_skip_verify,
        ca_pem,
        pinned_hashes,
        congestion_control,
        idle_timeout_ms,
        keep_alive_interval_ms,
        qpack_max_table_capacity,
        limits,
    } = *options;
    let key = crate::zero_rtt::TlsIdentityKey::new(insecure_skip_verify, ca_pem, pinned_hashes);
    let (mut tls_config, store) =
        crate::zero_rtt::shared_tls_for_identity(&key, ca_pem, pinned_hashes)
            .map_err(WtError::from_wire)?;
    let tickets = crate::zero_rtt::ConnectTickets::attach(&mut tls_config, store);

    let transport_config = build_quic_transport_config(
        congestion_control,
        idle_timeout_ms,
        keep_alive_interval_ms,
        limits,
    );
    let destination_ip = connect_destination_ip(connect_url, custom_resolver.as_ref());
    let mut config = wtransport::ClientConfig::builder()
        .with_bind_config(client_bind_config(destination_ip))
        .with_custom_tls_and_transport(tls_config, transport_config)
        .enable_0rtt(true)
        .qpack_max_table_capacity(qpack_max_table_capacity)
        .build();
    if let Some(resolver) = custom_resolver {
        config.set_dns_resolver(resolver);
    }

    let endpoint = wtransport::Endpoint::client(config)
        .map_err(|error| WtError::foreign(error.to_string()))?;
    let conn = tokio::time::timeout(
        tokio::time::Duration::from_millis(handshake_timeout_ms),
        endpoint.connect_0rtt(connect_url),
    )
    .await
    .map_err(|_| WtError::bare(WtCode::EHandshakeTimeout))?
    .map_err(map_connecting_error)?;
    let has_0rtt = tickets.offered_early_data();

    let accepted: Arc<std::sync::OnceLock<bool>> = Arc::new(std::sync::OnceLock::new());
    // A connection that sent no early data (no ticket, or 0-RTT refused
    // locally) is already confirmed: `handshake_confirmed()` is ready on its
    // first poll. Record that before connect resolves so `handshakeConfirmed`
    // is true the moment the session reaches JS, instead of racing the
    // watcher task below onto the runtime.
    let ready = {
        let confirmed = conn.handshake_confirmed();
        let mut confirmed = std::pin::pin!(confirmed);
        let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
        match std::future::Future::poll(confirmed.as_mut(), &mut cx) {
            std::task::Poll::Ready(result) => Some(result),
            std::task::Poll::Pending => None,
        }
    };
    if let Some(result) = ready {
        let _ = accepted.set(result);
    } else {
        let accepted_writer = Arc::clone(&accepted);
        let conn_watch = conn.clone();
        CLIENT_RUNTIME.spawn(async move {
            let result = conn_watch.handshake_confirmed().await;
            let _ = accepted_writer.set(result);
        });
    }

    let addr = conn.remote_address();
    let peer_ip = addr.ip().to_string();
    let peer_port = addr.port() as u32;

    Ok(RunConnectResult {
        id,
        peer_ip,
        peer_port,
        conn,
        endpoint: Some(Arc::new(endpoint)),
        release_guard: None,
        zero_rtt: Some(crate::zero_rtt::ZeroRttHandleState { has_0rtt, accepted }),
    })
}
