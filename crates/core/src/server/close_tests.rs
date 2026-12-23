//! Every caller of a server's close gets the one close there is.

use super::*;
use crate::server_metrics::ServerMetrics;
use crate::{LogEvent, SessionEvent};
use std::sync::atomic::Ordering;
use tokio::sync::mpsc;

const TIMING: CloseDrainTiming = CloseDrainTiming {
    grace_period: Duration::from_millis(20),
    abort_period: Duration::from_millis(20),
    poll_interval: Duration::from_millis(2),
    socket_release: Duration::from_millis(20),
};

struct Closing {
    server: Arc<Server>,
    shutdown: watch::Receiver<()>,
    sessions: mpsc::Receiver<SessionEvent>,
    logs: mpsc::Receiver<LogEvent>,
}

fn server() -> Closing {
    let (shutdown_tx, shutdown) = watch::channel(());
    let (session_tx, sessions) = mpsc::channel(1);
    let (log_tx, logs) = mpsc::channel(1);
    let state = ServerRuntimeState {
        shutdown_tx: Some(shutdown_tx),
        tls_resolver: crate::server_tls::build_default_dev_resolver().expect("resolver"),
        explicit_default_cert: true,
    };
    let server = Server::new(
        crate::engine::for_tests(),
        crate::engine::next_server_id(),
        Arc::<ServerMetrics>::default(),
        Some(session_tx),
        Some(log_tx),
        state,
    );
    Closing {
        server,
        shutdown,
        sessions,
        logs,
    }
}

async fn soon<T>(what: &str, future: impl Future<Output = T>) -> T {
    tokio::time::timeout(Duration::from_secs(5), future)
        .await
        .unwrap_or_else(|_| panic!("{what} took too long"))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_first_step_is_done_when_close_returns_and_the_drain_needs_no_caller() {
    let mut closing = server();
    assert!(!closing.server.is_closing());
    drop(closing.server.close_within(TIMING));
    assert!(closing.server.is_closing());
    assert!(
        closing.shutdown.has_changed().unwrap_or(true),
        "stopped accepting"
    );
    let ended = closing.sessions.try_recv();
    assert!(matches!(
        ended,
        Err(mpsc::error::TryRecvError::Disconnected)
    ));
    // The log channel closes when the drain is over.
    assert!(soon("the drain", closing.logs.recv()).await.is_none());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn calls_share_one_close_and_its_result() {
    let closing = server();
    closing
        .server
        .metrics
        .session_tasks_active
        .store(1, Ordering::SeqCst);
    let first = closing.server.close_within(CloseDrainTiming {
        grace_period: Duration::from_secs(5),
        ..TIMING
    });
    // Re-armed: a second close would take it.
    let (session_tx, _sessions) = mpsc::channel(1);
    *closing.server.session_tx.lock().unwrap() = Some(session_tx);
    let second = closing.server.close();
    closing
        .server
        .metrics
        .session_tasks_active
        .store(0, Ordering::SeqCst);
    let (first, second) = soon("both", async { tokio::join!(first, second) }).await;
    assert!(first.is_ok() && second.is_ok(), "{first:?} {second:?}");
    assert!(soon("a late call", closing.server.close()).await.is_ok());
    assert!(
        closing.server.session_tx.lock().unwrap().is_some(),
        "closed once"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_failed_close_tells_everyone_and_can_be_asked_for_again() {
    let closing = server();
    let stuck = &closing.server.metrics.session_tasks_active;
    stuck.store(1, Ordering::SeqCst);
    let calls = [
        closing.server.close_within(TIMING),
        closing.server.close_within(TIMING),
    ];
    for call in calls {
        let error = soon("a failed close", call).await.unwrap_err().to_string();
        assert!(error.contains("sessionTasksActive=1"), "{error}");
    }
    stuck.store(0, Ordering::SeqCst);
    let again = soon("the retry", closing.server.close_within(TIMING)).await;
    assert!(again.is_ok(), "{again:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_close_that_panicked_as_it_began_fails_and_can_be_asked_for_again() {
    let closing = server();
    crate::panic_guard::PANIC_POINTS
        .lock()
        .unwrap()
        .push((closing.server.id, "close"));
    let panicked = soon("the panic", closing.server.close_within(TIMING)).await;
    assert_eq!(panicked.unwrap_err().code, crate::error::WtCode::EInternal);
    assert!(closing.server.close_within(TIMING).await.is_ok());
}
