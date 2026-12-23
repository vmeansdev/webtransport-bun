use super::accept_loop;
use crate::server_accept::handshake::AcceptCtx;
use crate::server_metrics::ServerMetrics;
use std::sync::Arc;
use std::time::Duration;
use wtransport::error::ConnectionError;
use wtransport::{Endpoint, Identity, ServerConfig};

fn loopback_server() -> Endpoint<wtransport::endpoint::endpoint_side::Server> {
    let identity = Identity::self_signed(["localhost", "127.0.0.1"]).expect("identity");
    Endpoint::server(
        ServerConfig::builder()
            .with_bind_address(([127, 0, 0, 1], 0).into())
            .with_identity(identity)
            .build(),
    )
    .expect("server endpoint")
}

/// A session of another endpoint registered under `owner`, and the client
/// side that sees how the server closes it.
async fn registered_session(
    owner: u64,
) -> (
    wtransport::Connection,
    Endpoint<wtransport::endpoint::endpoint_side::Server>,
) {
    let server = loopback_server();
    let port = server.local_addr().expect("server addr").port();
    let client_cfg = crate::client::insecure_loopback_client_config().expect("client cfg");
    let client = Endpoint::client(client_cfg).expect("client endpoint");
    let (accepted, connected) = tokio::join!(
        async { server.accept().await.await?.accept().await },
        client.connect(format!("https://127.0.0.1:{port}/")),
    );
    let accepted = accepted.expect("server session");
    crate::session_registry::for_tests().insert(
        format!("accept-loop-{owner}"),
        owner,
        accepted,
        Arc::new(ServerMetrics::default()),
        crate::limits::Limits::default(),
        crate::session_registry::Arrival::Ordinary,
    );
    (connected.expect("client session"), server)
}

/// quinn ends `accept` when its endpoint driver is lost; the loop must end
/// without panicking and close the server's sessions as a contained panic
/// would have, with code 0 and `panic teardown`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_lost_endpoint_ends_the_accept_loop_and_closes_its_sessions() {
    let owner = 0xacce_9700;
    tokio::time::timeout(Duration::from_secs(10), async {
        let (client_side, _other_server) = registered_session(owner).await;
        let server_ep = loopback_server();
        let quic = server_ep.quic_endpoint().clone();
        let (_shutdown_tx, shutdown_rx) = tokio::sync::watch::channel(());
        let ctx = AcceptCtx {
            engine: std::sync::Arc::clone(crate::engine::for_tests()),
            owner_server_id: owner,
            metrics: Arc::new(ServerMetrics::default()),
            limits: crate::limits::Limits::default(),
            rate_limits: crate::rate_limit::RateLimits::default(),
            session_tx: None,
            request_tx: None,
            log_tx: None,
            log_text: crate::LogText::Redacted,
            early_data: crate::server_spawn::EarlyData::Off,
            shutdown: shutdown_rx.clone(),
        };
        let accept = tokio::spawn(accept_loop(server_ep, shutdown_rx, ctx));
        quic.close(0u32.into(), b"panic teardown");
        accept
            .await
            .expect("the accept loop must end without panicking");
        match client_side.closed().await {
            ConnectionError::ApplicationClosed(close) => {
                assert_eq!(close.code().into_inner(), 0);
                assert_eq!(close.reason(), b"panic teardown");
            }
            other => panic!("expected the panic-teardown close, got {other:?}"),
        }
        assert_eq!(
            crate::session_registry::for_tests().owner_entry_count(owner),
            0
        );
    })
    .await
    .expect("the accept loop must end within 10s");
}
