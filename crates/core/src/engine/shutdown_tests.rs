//! An engine that is shut down or dropped leaves nothing behind, and another
//! engine of the process does not notice.

use super::{Engine, EngineConfig};
use crate::client::{ClientConfig, ClientSession, ClientTrust};
use crate::engine::EngineState;
use crate::error::WtResult;
use crate::limits::Limits;
use crate::server::{Server, ServerRuntimeState};
use crate::server_spawn::{ServerSpawn, spawn_server_instance};
use std::sync::{Arc, Weak};
use std::time::Duration;
use tokio::sync::mpsc;

const SOON: Duration = Duration::from_secs(10);

async fn soon<T>(what: &str, future: impl Future<Output = T>) -> T {
    tokio::time::timeout(SOON, future)
        .await
        .unwrap_or_else(|_| panic!("{what} took longer than {SOON:?}"))
}

fn start_server(engine: &Engine) -> WtResult<(Arc<Server>, u16)> {
    let id = crate::engine::next_server_id();
    let metrics = Arc::default();
    let tls_resolver = crate::server_tls::build_default_dev_resolver().expect("dev resolver");
    let spawn = ServerSpawn {
        engine: Arc::clone(engine.state()),
        ..ServerSpawn::local(id, Arc::clone(&metrics), Arc::clone(&tls_resolver))
    };
    let (shutdown_tx, port) = spawn_server_instance(spawn).map_err(crate::error::from_reason)?;
    let state = ServerRuntimeState {
        shutdown_tx: Some(shutdown_tx),
        tls_resolver,
        explicit_default_cert: false,
    };
    let server = Server::new(engine.state(), id, metrics, None, None, state);
    Ok((server, port))
}

struct Client {
    session: ClientSession,
    closes: mpsc::UnboundedReceiver<()>,
}

async fn connect(engine: &Engine, port: u16, allow_pooling: bool) -> WtResult<Client> {
    let config = ClientConfig {
        trust: ClientTrust::Insecure,
        allow_pooling,
        ..ClientConfig::default()
    };
    let (closed, closes) = mpsc::unbounded_channel();
    let session = ClientSession::connect(
        engine.state(),
        &format!("https://127.0.0.1:{port}/"),
        Ok(&config),
        Limits::default(),
        None,
        move |_| {
            let _ = closed.send(());
        },
    )
    .await?;
    Ok(Client { session, closes })
}

/// Waits for the last task, waiter or handle to let the state go.
async fn gone(state: &Weak<EngineState>) {
    soon("the engine's state", async {
        while state.strong_count() > 0 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await;
}

fn assert_port_is_free(port: u16) {
    std::net::UdpSocket::bind(("127.0.0.1", port)).expect("the server's port is free again");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn engines_can_be_made_and_shut_down_over_and_over() {
    for round in 0..8 {
        let engine = Engine::new();
        let state = Arc::downgrade(engine.state());
        let (server, port) = start_server(&engine).expect("server");
        let mut client = soon("connect", connect(&engine, port, round % 2 == 0))
            .await
            .expect("connect");
        // Waiters no peer will ever answer, on the caller's own runtime.
        let datagrams = client.session.datagram_read_state();
        let read = tokio::spawn(async move { datagrams.read_batch(1).await });
        let accept = tokio::spawn(client.session.accept_uni_stream());
        let stream = soon("open", client.session.create_bidi_stream())
            .await
            .expect("a stream still open at shutdown");

        soon("shutdown", engine.shutdown(SOON))
            .await
            .expect("everything ended within the grace period");

        soon("the client's close", client.closes.recv()).await;
        assert!(soon("a datagram read", read).await.unwrap().is_none());
        let accepted = soon("a stream accept", accept).await.unwrap();
        assert!(matches!(accepted, Ok(None) | Err(_)), "round {round}");
        assert_port_is_free(port);
        assert_eq!(engine.state().sessions.owner_entry_count(server.id), 0);
        assert_eq!(engine.state().tasks.server_task_count(server.id), 0);
        assert_eq!(engine.state().async_ops.owner_pending(server.id), 0);

        let refused = start_server(&engine)
            .err()
            .expect("no server after shutdown");
        assert!(refused.to_string().contains("the engine is shut down"));
        let refused = connect(&engine, port, false).await.err();
        let refused = refused.expect("no client after shutdown").to_string();
        assert_eq!(refused, "E_SESSION_CLOSED: the engine is shut down");

        drop((stream, client, server, engine));
        gone(&state).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_dropped_engine_stops_what_it_ran() {
    let engine = Engine::new();
    let state = Arc::downgrade(engine.state());
    let (server, port) = start_server(&engine).expect("server");
    let client = soon("connect", connect(&engine, port, false))
        .await
        .expect("connect");
    let accept = tokio::spawn(client.session.accept_uni_stream());
    drop(engine);
    let accepted = soon("a stream accept", accept).await.unwrap();
    assert!(accepted.is_err());
    drop((client, server));
    gone(&state).await;
    soon("the port", async {
        while std::net::UdpSocket::bind(("127.0.0.1", port)).is_err() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn shutting_one_engine_down_leaves_another_alone() {
    let (first, second) = (Engine::new(), Engine::new());
    let (server_a, port_a) = start_server(&first).expect("first server");
    let (server_b, port_b) = start_server(&second).expect("second server");
    let _a = soon("connect", connect(&first, port_a, true))
        .await
        .unwrap();
    let mut b = soon("connect", connect(&second, port_b, true))
        .await
        .unwrap();

    for (engine, own, other) in [
        (&first, &server_a, &server_b),
        (&second, &server_b, &server_a),
    ] {
        let state = engine.state();
        assert_eq!(state.sessions.owner_entry_count(own.id), 1);
        assert_eq!(state.sessions.owner_entry_count(other.id), 0);
        assert_eq!(state.limiter.owner_entry_count(other.id), 0);
        let pool = state.client_pool.metrics();
        assert_eq!(
            (pool.hits, pool.misses),
            (0, 1),
            "each engine has its own pool"
        );
    }

    soon("shutdown", first.shutdown(SOON))
        .await
        .expect("shutdown");

    assert_port_is_free(port_a);
    assert_eq!(second.state().sessions.owner_entry_count(server_b.id), 1);
    assert!(b.closes.try_recv().is_err(), "the other client stays open");
    soon("a stream", b.session.create_bidi_stream())
        .await
        .expect("the other engine still opens streams");
    let late = soon("connect", connect(&second, port_b, true)).await;
    late.expect("and still takes clients");
    assert_eq!(second.state().client_pool.metrics().hits, 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_shutdown_cut_short_says_so_and_still_leaves_nothing() {
    let engine = Engine::new();
    let state = Arc::downgrade(engine.state());
    let (server, port) = start_server(&engine).expect("server");
    // An operation its owner never finishes holds the server's drain open.
    let ops = engine.state().async_ops.owner_ops(server.id);
    let pending = crate::async_ops::AsyncOpGuard::new(&ops, crate::async_ops::AsyncOpKind::Stream);
    let grace = Duration::from_millis(100);
    let error = soon("shutdown", engine.shutdown(grace)).await.unwrap_err();
    assert_eq!(
        error.to_string(),
        "E_BACKPRESSURE_TIMEOUT: engine shutdown cut short after 100 ms"
    );
    assert_port_is_free(port);
    drop((pending, server, engine));
    gone(&state).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn runtimes_stop_when_the_system_has_no_thread_left_to_wait_on_them() {
    struct Held(Option<tokio::sync::oneshot::Sender<()>>);
    impl Drop for Held {
        fn drop(&mut self) {
            // Longer than the stop's first look at the runtime.
            std::thread::sleep(Duration::from_millis(50));
            let _ = self.0.take().map(|dropped| dropped.send(()));
        }
    }
    let engine = Engine::new();
    let state = Arc::downgrade(engine.state());
    let runtimes = [
        engine.state().server_runtime().clone(),
        engine.state().client_runtime().clone(),
    ];
    let mut tasks = Vec::new();
    for runtime in &runtimes {
        let (held, dropped) = tokio::sync::oneshot::channel();
        let held = Held(Some(held));
        runtime.spawn(async move {
            let _held = held;
            std::future::pending::<()>().await;
        });
        tasks.push(dropped);
    }
    let refuse = |_| Err(std::io::Error::from(std::io::ErrorKind::WouldBlock));

    soon("the stop", engine.state().stop_runtimes_on(SOON, refuse)).await;

    for mut dropped in tasks {
        dropped.try_recv().expect("no task outlives the stop");
    }
    soon("shutdown", engine.shutdown(SOON))
        .await
        .expect("a later shutdown finds nothing left to stop");
    drop(engine);
    gone(&state).await;
}

#[test]
fn each_engine_has_the_server_threads_it_was_made_with() {
    let with = |n| {
        Engine::with_config(EngineConfig {
            server_threads: Some(n),
        })
    };
    let workers = |engine: &Engine| engine.state().server_runtime().metrics().num_workers();
    let (one, many) = (with(1).unwrap(), with(12).unwrap());
    assert_eq!((workers(&one), workers(&many)), (1, 12));
    assert_eq!(one.state().client_runtime().metrics().num_workers(), 1);
    for n in [0, 1025] {
        let refused = with(n).err().map(|error| error.to_string());
        let said = format!("E_INVALID_ARGUMENT: an engine has 1 to 1024 server threads, not {n}");
        assert_eq!(refused, Some(said));
    }
}
