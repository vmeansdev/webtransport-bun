//! Reference WebTransport server using wtransport directly.
//! Used for interop testing and debugging — not part of the production addon.
//! Supports datagrams, bidirectional streams, and unidirectional streams (echo).
//!
//! Starts an HTTP health server on 127.0.0.1:4434 for Playwright readiness probing
//! (QUIC/HTTP3 does not respond to regular HTTP GET).

mod admission;
use admission::Admission;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use tokio::io::AsyncReadExt;
use tokio::io::AsyncWriteExt;
use wtransport::Endpoint;
use wtransport::Identity;
use wtransport::ServerConfig;

const HEALTH_PORT: u16 = 4434;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    println!("reference-server: Starting up...");

    let identity = Identity::self_signed(["localhost", "127.0.0.1", "::1"])?;

    let admission = std::env::var("REF_MAX_SESSIONS")
        .ok()
        .map(|v| v.parse::<usize>())
        .transpose()?
        .map(|n| Arc::new(Mutex::new(Admission::new(n))));
    let health = admission.clone();
    let ready_dir = std::env::var_os("WT_REFERENCE_READY_DIR").map(std::path::PathBuf::from);
    let config = ServerConfig::builder()
        .with_bind_default(if ready_dir.is_some() { 0 } else { 4433 })
        .with_identity(identity)
        .build();

    let server = Endpoint::server(config)?;
    println!("reference-server: Listening on {}", server.local_addr()?);

    // HTTP health server for Playwright webServer readiness (QUIC doesn't respond to HTTP GET)
    let health_port = if ready_dir.is_some() { 0 } else { HEALTH_PORT };
    let listener =
        tokio::net::TcpListener::bind(SocketAddr::from(([127, 0, 0, 1], health_port))).await?;
    let health_port = listener.local_addr()?.port();
    println!("reference-server: Health server on http://127.0.0.1:{health_port}");
    if let Some(dir) = ready_dir {
        // Publish both bound ports atomically to the process that owns this run.
        let pending = dir.join("ports.tmp");
        std::fs::write(
            &pending,
            format!("{} {health_port}", server.local_addr()?.port()),
        )?;
        std::fs::rename(pending, dir.join("ports"))?;
    }
    tokio::spawn(async move {
        loop {
            let (mut stream, _) = match listener.accept().await {
                Ok(x) => x,
                Err(e) => {
                    eprintln!("reference-server: health listener accept failed: {e}");
                    // Errors such as EMFILE persist until a descriptor frees;
                    // retrying at once would spin a worker and flood stderr.
                    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
                    continue;
                }
            };
            if let Some(state) = &health {
                let mut line = Vec::new();
                let request = async {
                    while line.len() < 512 {
                        let b = stream.read_u8().await?;
                        line.push(b);
                        if b == b'\n' {
                            break;
                        }
                    }
                    Ok::<_, std::io::Error>(())
                };
                if !matches!(
                    tokio::time::timeout(std::time::Duration::from_secs(1), request).await,
                    Ok(Ok(()))
                ) {
                    continue;
                }
                let body = if line.starts_with(b"GET /metrics ") {
                    Admission::lock(state).json()
                } else {
                    String::new()
                };
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = tokio::time::timeout(
                    std::time::Duration::from_secs(1),
                    stream.write_all(response.as_bytes()),
                )
                .await;
                continue;
            }
            if let Err(e) = stream
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                .await
            {
                eprintln!("reference-server: health response write failed: {e}");
                continue;
            }
            if let Err(e) = stream.flush().await {
                eprintln!("reference-server: health response flush failed: {e}");
            }
        }
    });

    loop {
        let incoming = server.accept().await;
        let admission = admission.clone();
        tokio::spawn(async move {
            match incoming.await {
                Ok(session_request) => {
                    println!(
                        "reference-server: Session request from {:?}",
                        session_request.authority()
                    );
                    if let Some(state) = admission {
                        let Some(permit) = Admission::acquire(&state) else {
                            let _ = session_request.too_many_requests().await;
                            return;
                        };
                        if let Ok(conn) = session_request.accept().await {
                            admission::exercise(conn, permit).await;
                        }
                        return;
                    }
                    match session_request.accept().await {
                        Ok(connection) => {
                            println!(
                                "reference-server: Accepted WebTransport session from {:?}",
                                connection.remote_address()
                            );

                            // Spawn tasks for bidi, uni, and datagrams in parallel
                            let conn_bidi = connection.clone();
                            let conn_uni = connection.clone();

                            // Bidi stream echo
                            tokio::spawn(async move {
                                if let Ok((mut send, mut recv)) = conn_bidi.accept_bi().await {
                                    let mut buf = vec![0; 1024];
                                    if let Ok(Some(n)) = recv.read(&mut buf).await {
                                        if let Err(e) = send.write_all(&buf[..n]).await {
                                            eprintln!(
                                                "reference-server: bidi echo write failed: {e}"
                                            );
                                        }
                                    }
                                }
                            });

                            // Uni stream echo (client sends, we read and echo back on new uni stream)
                            tokio::spawn(async move {
                                if let Ok(mut recv) = conn_uni.accept_uni().await {
                                    let mut buf = vec![0; 1024];
                                    if let Ok(Some(n)) = recv.read(&mut buf).await {
                                        if let Ok(opening) = conn_uni.open_uni().await {
                                            if let Ok(mut send) = opening.await {
                                                if let Err(e) = send.write_all(&buf[..n]).await {
                                                    eprintln!(
                                                        "reference-server: uni echo write failed: {e}"
                                                    );
                                                }
                                            }
                                        }
                                    }
                                }
                            });

                            // Datagram echo
                            tokio::spawn(async move {
                                if let Ok(dgram) = connection.receive_datagram().await {
                                    let _ = connection.send_datagram(dgram.as_ref());
                                }
                            });
                        }
                        Err(err) => {
                            eprintln!("reference-server: Error accepting session: {:?}", err);
                        }
                    }
                }
                Err(err) => {
                    eprintln!("reference-server: Error accepting connection: {:?}", err);
                }
            }
        });
    }
}
