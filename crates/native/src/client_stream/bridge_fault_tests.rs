//! What a bridged read reports once the receive bridge has ended, and what a
//! stop or a dispose that lands while a bridge is starting leaves behind.

use super::bidi_lifecycle::AFTER_DISPOSE_TOOK_WRITE_TX;
use super::client_stream_tests::{Loopback, loopback_pair_with, server_slot};
use super::*;
use crate::stream_fault::StreamFault;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

const BOUND: Duration = Duration::from_secs(5);

async fn bounded<T>(what: &str, wait: impl std::future::Future<Output = T>) -> T {
    let out = tokio::time::timeout(BOUND, wait).await;
    out.unwrap_or_else(|_| panic!("timed out: {what}"))
}

/// A peer-opened bidi stream as the server accepts it: deferred, delivered,
/// with one byte already on its receive half.
async fn accepted_bidi(lb: &Loopback) -> (ClientBidiStreamHandle, wtransport::SendStream) {
    let (mut peer_send, _peer_recv) = bounded("open", async {
        lb.client
            .open_bi()
            .await
            .expect("open")
            .await
            .expect("bidi")
    })
    .await;
    peer_send.write_all(&[1]).await.expect("announce");
    let (send, recv) = bounded("accept", lb.server.accept_bi())
        .await
        .expect("accept");
    let (_slot, guard) = server_slot(true);
    let handle = ClientBidiStreamHandle::new_deferred(recv, send, guard, None, 0);
    handle.mark_delivered();
    (handle, peer_send)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_bridged_bidi_read_reports_the_peer_reset_the_bridge_recorded() {
    let lb = loopback_pair_with(None).await;
    let (handle, mut peer_send) = accepted_bidi(&lb).await;
    handle
        .ensure_deferred_read_bridge()
        .await
        .expect("install the read bridge");
    let first = bounded("the first chunk", handle.read_inner())
        .await
        .expect("read")
        .expect("data");
    assert_eq!(first.as_ref(), &[1]);
    peer_send.reset(42).expect("peer reset");
    let err = bounded("the reset", handle.read_inner())
        .await
        .err()
        .expect("a bridged read must not take a reset for the end of the data");
    assert_eq!(err.to_string(), StreamFault::PeerReset(42).message());
}

fn receive_budget(stream_queued: &Arc<AtomicU64>) -> StreamBudget {
    StreamBudget {
        server_metrics: Arc::new(crate::server_metrics::ServerMetrics::default()),
        session_metrics: Arc::new(crate::session_registry::SessionMetrics::default()),
        stream_queued: Arc::clone(stream_queued),
        max_global: 1 << 20,
        max_session: 1 << 18,
        max_stream: 1 << 16,
        capacity_notify: StreamBudget::new_notify(),
        direction: BudgetDirection::Receive,
        backpressure_timeout_ms: 1000,
        client_log: None,
    }
}

async fn until(what: &str, done: impl Fn() -> bool) {
    bounded(what, async {
        while !done() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_bridge_started_under_a_stop_gives_its_queued_reservations_back_at_once() {
    let lb = loopback_pair_with(None).await;
    let (mut peer_send, _peer_recv) = bounded("open", async {
        lb.client
            .open_bi()
            .await
            .expect("open")
            .await
            .expect("bidi")
    })
    .await;
    peer_send.write_all(&[7; 64]).await.expect("peer write");
    let (send, recv) = bounded("accept", lb.server.accept_bi())
        .await
        .expect("accept");
    let stream_queued = Arc::new(AtomicU64::new(0));
    let budget = receive_budget(&stream_queued);
    let session = Arc::clone(&budget.session_metrics);
    let (_slot, guard) = server_slot(true);
    let handle = ClientBidiStreamHandle::new_deferred_with_budget(
        recv,
        send,
        guard,
        budget.clone(),
        BridgeRuntime::Server { owner: 0 },
    );
    handle.mark_delivered();
    // The bridge start, cut where a stop can land: spawned, not installed.
    let (recv, guard) = handle
        .deferred_recv
        .lock()
        .unwrap()
        .take()
        .expect("deferred");
    let parts = spawn_recv_bridge_on_with_permit(
        handle.bridge_runtime,
        recv,
        Some(guard),
        Some(budget),
        None,
    );
    until("the bridge queues the peer's bytes", || {
        stream_queued.load(Ordering::Acquire) > 0
    })
    .await;
    handle.stop_sending_inner(9).expect("stop sending");
    let err = install_read_bridge(handle.read_bridge_slots(), parts)
        .expect_err("a bridge started under a stop must not be installed");
    assert_eq!(err.to_string(), "E_STREAM_RESET");
    until("the queued chunks give their reservations back", || {
        stream_queued.load(Ordering::Acquire) == 0
            && session.queued_bytes.load(Ordering::Acquire) == 0
    })
    .await;
    let err = bounded("a later read", handle.read_inner())
        .await
        .err()
        .expect("a read after the stop rejects");
    assert!(
        err.to_string().starts_with("E_STREAM_RESET"),
        "{}",
        err.to_string()
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_first_write_racing_dispose_starts_no_bridge_on_the_disposed_handle() {
    let lb = loopback_pair_with(None).await;
    let (handle, _peer_send) = accepted_bidi(&lb).await;
    let handle = Arc::new(handle);
    let racer = Arc::clone(&handle);
    let outcome = Arc::new(std::sync::Mutex::new(None));
    let seen = Arc::clone(&outcome);
    AFTER_DISPOSE_TOOK_WRITE_TX.with(|hook| {
        hook.set(Some(Box::new(move || {
            let (tx, rx) = std::sync::mpsc::channel();
            let writer = std::thread::spawn(move || {
                let _ = tx.send(racer.ensure_write_tx().map(drop));
            });
            // A writer the dispose lock keeps out cannot answer in time;
            // it is joined after dispose lets go of the lock.
            let early = rx.recv_timeout(Duration::from_millis(200)).ok();
            *seen.lock().unwrap() = Some((early, rx, writer));
        })))
    });
    handle.dispose_resources();
    let (early, rx, writer) = outcome.lock().unwrap().take().expect("the hook ran");
    let result = match early {
        Some(result) => result,
        None => rx
            .recv_timeout(BOUND)
            .expect("the first write ends once dispose is done"),
    };
    writer.join().expect("writer thread");
    let err = result.expect_err("a write raced into a disposed handle");
    assert_eq!(err.to_string(), "E_STREAM_RESET");
    assert!(
        handle.write_tx.lock().unwrap().is_none(),
        "a disposed handle holds a write bridge"
    );
}
