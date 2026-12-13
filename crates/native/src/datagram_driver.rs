//! The wtransport driver's datagram read path, as seen by this addon.
//!
//! The vendored driver reads each connection's datagrams in a dedicated task
//! (`"pump"`, the default) or inline in its select loop (`"legacy"`, selected
//! by `WTRANSPORT_DATAGRAM_PUMP=0` for paired campaign measurement). The mode
//! is resolved once per process; this module only reports it.

/// `"pump"` or `"legacy"`: the path this process's drivers actually use.
pub(crate) fn effective_mode() -> &'static str {
    mode_name(wtransport::datagram_driver_stats().pump)
}

fn mode_name(pump: bool) -> &'static str {
    if pump {
        "pump"
    } else {
        "legacy"
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;
    use wtransport::{ClientConfig, Endpoint, Identity, ServerConfig, VarInt};

    #[test]
    fn mode_names_are_the_campaign_vocabulary() {
        assert_eq!(mode_name(true), "pump");
        assert_eq!(mode_name(false), "legacy");
    }

    // The mode is cached and the counters are shared by all connections.
    // Give each configuration its own process with just this test running.
    #[tokio::test]
    async fn pump_tasks_end_with_their_connections() {
        const CHILD: &str = "WT_TEST_DATAGRAM_DRIVER_CHILD";
        if let Ok(mode) = std::env::var(CHILD) {
            assert_eq!(effective_mode(), mode);
            check_driver(if mode == "pump" { 2 } else { 0 }).await;
            return;
        }

        let name = std::thread::current().name().unwrap().to_owned();
        assert!(name.ends_with("::pump_tasks_end_with_their_connections"));
        for mode in ["pump", "legacy"] {
            let mut command = std::process::Command::new(std::env::current_exe().unwrap());
            command.args(["--exact", &name]).env(CHILD, mode);
            if mode == "pump" {
                command.env_remove("WTRANSPORT_DATAGRAM_PUMP");
            } else {
                command.env("WTRANSPORT_DATAGRAM_PUMP", "0");
            }
            let mut child = command.spawn().expect("start isolated driver test");
            let deadline = std::time::Instant::now() + Duration::from_secs(40);
            loop {
                if let Some(status) = child.try_wait().expect("poll driver test") {
                    assert!(status.success(), "datagram driver {mode} failed");
                    break;
                }
                if std::time::Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    panic!("datagram driver {mode} child timed out");
                }
                std::thread::sleep(Duration::from_millis(10));
            }
        }
    }

    async fn check_driver(expected_pumps: u64) {
        let before = wtransport::datagram_driver_stats();
        assert_eq!(before.pumps_live, 0);
        assert_eq!(before.pumps_spawned, 0);
        let identity = Identity::self_signed(["localhost", "127.0.0.1"]).expect("identity");
        let server = Endpoint::server(
            ServerConfig::builder()
                .with_bind_address(([127, 0, 0, 1], 0).into())
                .with_identity(identity)
                .build(),
        )
        .expect("server endpoint");
        let port = server.local_addr().expect("server addr").port();
        let accept = tokio::spawn(async move {
            let request = server.accept().await.await.expect("incoming");
            let session = request.accept().await.expect("session");
            (server, session)
        });
        let client = Endpoint::client(
            ClientConfig::builder()
                .with_bind_default()
                .with_no_cert_validation()
                .build(),
        )
        .expect("client endpoint");
        let connection = tokio::time::timeout(
            Duration::from_secs(10),
            client.connect(format!("https://127.0.0.1:{port}")),
        )
        .await
        .expect("connect within 10s")
        .expect("connect");
        let (server, session) = tokio::time::timeout(Duration::from_secs(5), accept)
            .await
            .expect("accept within 5s")
            .expect("accept task");

        connection.send_datagram(b"ping").expect("send");
        let got = tokio::time::timeout(Duration::from_secs(5), session.receive_datagram())
            .await
            .expect("datagram within 5s")
            .expect("datagram");
        assert_eq!(&got.payload()[..], b"ping");
        let during = wtransport::datagram_driver_stats();
        assert_eq!(during.pumps_spawned, expected_pumps);
        assert_eq!(during.pumps_live, expected_pumps);

        connection.close(VarInt::from_u32(0), b"done");
        tokio::time::timeout(Duration::from_secs(5), session.closed())
            .await
            .expect("peer observes close within 5s");
        drop((connection, session, server, client));

        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        loop {
            let live = wtransport::datagram_driver_stats().pumps_live;
            if live == 0 {
                break;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "{live} pump task(s) still live (baseline {}) 10s after close",
                before.pumps_live
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }
}
