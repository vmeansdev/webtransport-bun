use super::resolver::StaticSocketResolver;
use super::{RunConnectResult, run_connect_0rtt};
use crate::zero_rtt::{TlsIdentityKey, shared_tls_for_identity};
use std::sync::Arc;
use std::time::Duration;

const SNI: &str = "one-ticket.test";

fn start_0rtt_server(host: &str) -> (crate::server_spawn::ShutdownOnDrop, u16) {
    let (shutdown_tx, port) =
        crate::server_spawn::spawn_server_instance(crate::server_spawn::ServerSpawn {
            engine: std::sync::Arc::clone(crate::engine::for_tests()),
            host: host.to_string(),
            early_data: crate::server_spawn::EarlyData::ZeroRtt,
            ..crate::server_spawn::ServerSpawn::local(
                (1 << 60) - 1,
                Arc::default(),
                crate::server_tls::build_default_dev_resolver().expect("dev resolver"),
            )
        })
        .expect("0-RTT server start");
    (crate::server_spawn::ShutdownOnDrop(Some(shutdown_tx)), port)
}

async fn connect(port: u16) -> RunConnectResult {
    // A name, not an address: its lookup suspends the connect before it takes a
    // ticket, so two connects polled together are both under way by then.
    let dial = StaticSocketResolver::Host(format!("localhost:{port}"));
    let limits = crate::limits::Limits::default();
    let options = super::config::ClientTransportOptions {
        idle_timeout_ms: 30_000,
        keep_alive_interval_ms: 0,
        ..super::config::ClientTransportOptions::insecure_loopback(&limits)
    };
    run_connect_0rtt(
        crate::engine::for_tests(),
        "early".into(),
        &format!("https://{SNI}:{port}/"),
        Some(dial),
        None,
        &options,
        &super::ConnectDeadline::start(10_000),
    )
    .await
    .expect("connect")
}

fn offered_early_data(result: &RunConnectResult) -> bool {
    result.zero_rtt.as_ref().expect("0-RTT state").has_0rtt
}

/// Two connects race for one ticket: only the one that got it sent early data,
/// and only that one may say so.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn one_ticket_marks_only_the_connect_that_took_it() {
    let mut localhost = tokio::net::lookup_host("localhost:0")
        .await
        .expect("lookup");
    let host = localhost.next().expect("localhost").ip().to_string();
    let (_shutdown, port) = start_0rtt_server(&host);
    let key = TlsIdentityKey::new(true, None, &[]);
    let (_, store) = shared_tls_for_identity(&crate::engine::for_tests().zero_rtt, &key, None, &[])
        .expect("shared tls");
    let server = rustls::pki_types::ServerName::try_from(SNI).expect("name");

    let first = connect(port).await;
    assert!(!offered_early_data(&first), "no ticket existed yet");
    tokio::time::timeout(Duration::from_secs(5), async {
        while !store.keep_one_ticket(&server) {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the server mints a ticket");
    // Every ticket of that connection has landed before it is closed.
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(store.keep_one_ticket(&server));

    let (a, b) = tokio::join!(connect(port), connect(port));
    assert_eq!(
        [&a, &b]
            .map(offered_early_data)
            .iter()
            .filter(|o| **o)
            .count(),
        1,
        "one ticket is one early-data offer"
    );
}
