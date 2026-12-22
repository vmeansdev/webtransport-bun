//! A stream bridge that panics must not look like a clean end: the handle
//! reports `E_INTERNAL`, the peer sees a reset or STOP_SENDING, and every byte
//! and slot comes back. A bridge aborted at server close is no panic: its
//! reader and writer get the session-closed code and nothing is reported.

use super::bridge_end::{report_mark, reported_since};
use super::bridge_release_tests::{CAP, Rig, payload, settled};
use super::client_stream_tests::loopback_pair_with;
use super::*;
use crate::panic_guard::{PANIC_POINTS, panic_owner};
use crate::stream_fault::StreamFault;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::{mpsc, oneshot};

const BOUND: Duration = Duration::from_secs(3);
const FAULT: StreamFault = StreamFault::Code("E_INTERNAL");

fn arm(owner: u64, stage: &'static str) {
    PANIC_POINTS.lock().unwrap().push((owner, stage));
}

async fn bounded<T>(what: &str, wait: impl std::future::Future<Output = T>) -> T {
    let out = tokio::time::timeout(BOUND, wait).await;
    out.unwrap_or_else(|_| panic!("timed out: {what}"))
}

/// One admitted stream slot and the session counter that shows its release.
fn slot(bidi: bool) -> (StreamGuard, impl Fn() -> u64) {
    let metrics = Arc::new(crate::server_metrics::ServerMetrics::default());
    let session = Arc::new(crate::session_registry::SessionMetrics::default());
    metrics.streams_active.fetch_add(1, Ordering::Relaxed);
    let counter = if bidi {
        &session.streams_bidi_active
    } else {
        &session.streams_uni_active
    };
    counter.fetch_add(1, Ordering::Relaxed);
    let guard = StreamGuard::server(
        Arc::clone(&metrics),
        session,
        if bidi {
            crate::client_stream::StreamKind::Bidi
        } else {
            crate::client_stream::StreamKind::Uni
        },
        None,
    );
    (guard, move || {
        metrics.streams_active.load(Ordering::Relaxed)
    })
}

async fn released(active: impl Fn() -> u64) {
    bounded("the stream slot comes back", async {
        while active() != 0 {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    })
    .await;
}

async fn read_to_end(
    mut peer: wtransport::RecvStream,
) -> std::result::Result<(), wtransport::error::StreamReadError> {
    let mut buf = vec![0u8; CAP];
    bounded("the peer sees the stream end", async {
        while peer.read(&mut buf).await?.is_some() {}
        Ok(())
    })
    .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_uni_write_bridge_that_panics_mid_write_fails_every_writer_and_resets() {
    for runtime in [
        BridgeRuntime::server_for_tests(0),
        BridgeRuntime::client_for_tests(),
    ] {
        let (guard, active) = slot(false);
        let rig = Rig::on(runtime, Some(guard)).await;
        settled(rig.write(payload(CAP, 1))).await.expect("admitted");
        let peer = rig.accept_peer().await;
        rig.wait_queued("part of the chunk was accepted", |q| {
            q > 0 && q < CAP as u64
        })
        .await;
        let parked = rig.write(payload(CAP, 2));
        rig.wait_for_parked_write().await;
        let mark = report_mark();
        arm(rig.panic_owner, "mid-write");
        // Reading frees flow control, so the stalled write makes progress.
        let end = read_to_end(peer).await;
        assert_eq!(
            end.expect_err("a truncated stream must not end cleanly"),
            wtransport::error::StreamReadError::Reset(wtransport::VarInt::from_u32(0))
        );
        assert_eq!(settled(parked).await, Err("E_INTERNAL".to_string()));
        assert!(
            reported_since(mark, rig.panic_owner),
            "a panicking write bridge is reported"
        );
        rig.wait_queued("every send byte is given back", |q| q == 0)
            .await;
        released(active).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_bidi_write_bridge_that_panics_on_a_finish_fails_the_waiter() {
    let lb = loopback_pair_with(None).await;
    for runtime in [
        BridgeRuntime::server_for_tests(0),
        BridgeRuntime::client_for_tests(),
    ] {
        let opening = lb.client.open_bi().await.expect("open");
        let (mut send, _recv) = opening.await.expect("bidi");
        send.write_all(b"partial").await.expect("write");
        // Before the bridge runs: its reset may overtake the stream's header, and
        // the peer would then never see a stream at all.
        let (_peer_send, peer_recv) = bounded("the peer sees the stream", lb.server.accept_bi())
            .await
            .expect("accept");
        let (guard, active) = slot(true);
        let shared = Arc::new(Mutex::new(Some(guard)));
        let state = WriteState::new(runtime.clone());
        arm(panic_owner(&*state), "write command");
        let (tx, rx) = mpsc::channel(4);
        let (done_tx, done_rx) = oneshot::channel();
        tx.send(StreamCmd::FinishWithAck(done_tx)).await.unwrap();
        spawn_bidi_write_bridge_on(runtime, send, Arc::clone(&shared), rx, Arc::clone(&state));
        let outcome = bounded("the finish waiter settles", done_rx).await;
        assert_eq!(outcome, Ok(Err(FAULT)), "the finish waiter hears the fault");
        assert_eq!(state.fault(), Some(FAULT));
        read_to_end(peer_recv)
            .await
            .expect_err("a truncated stream must not end cleanly");
        released(active).await;
        assert!(shared.lock().unwrap().is_none());
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_read_bridge_that_panics_reports_the_fault_and_stops_the_peer() {
    let lb = loopback_pair_with(None).await;
    for runtime in [
        BridgeRuntime::server_for_tests(0),
        BridgeRuntime::client_for_tests(),
    ] {
        let mut peer = lb
            .client
            .open_uni()
            .await
            .expect("open")
            .await
            .expect("uni");
        peer.write_all(b"first").await.expect("write");
        let recv = bounded("accepted", lb.server.accept_uni())
            .await
            .expect("accept");
        let (guard, active) = slot(false);
        let (mut rx, _stop, fault) =
            spawn_recv_bridge_on_with_permit(runtime.clone(), recv, Some(guard), None, None);
        let first = bounded("the first chunk", rx.recv()).await;
        assert!(first.is_some());
        let mark = report_mark();
        arm(panic_owner(&*fault), "read");
        peer.write_all(b"second").await.expect("write");
        assert!(bounded("the reader ends", rx.recv()).await.is_none());
        assert_eq!(
            *fault.lock().unwrap(),
            Some(FAULT),
            "a reader must not take a panic for the end of the data"
        );
        assert!(
            reported_since(mark, panic_owner(&*fault)),
            "a panicking read bridge is reported"
        );
        // On the wire: a stream merely dropped is stopped with a bare 0.
        let stopped = peer.quic_stream().stopped();
        let code = bounded("the peer is told to stop", stopped).await;
        let application_0 = wtransport::proto::application_error::remap(0).into_inner();
        assert_eq!(
            code.map(|code| code.map(u64::from)),
            Ok(Some(application_0)),
            "stopped with application code 0"
        );
        released(active).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn bridges_aborted_at_server_close_report_the_session_closing_not_a_panic() {
    const CLOSED: StreamFault = StreamFault::Code("E_SESSION_CLOSED");
    let owner = u64::MAX - 0xb4;
    let runtime = BridgeRuntime::server_for_tests(owner);
    let lb = loopback_pair_with(None).await;
    let mut peer = lb
        .client
        .open_uni()
        .await
        .expect("open")
        .await
        .expect("uni");
    peer.write_all(b"first").await.expect("write");
    let recv = bounded("accepted", lb.server.accept_uni())
        .await
        .expect("accept");
    let (mut rx, _stop, read_fault) =
        spawn_recv_bridge_on_with_permit(runtime.clone(), recv, None, None, None);
    assert!(bounded("the first chunk", rx.recv()).await.is_some());
    let send = lb
        .server
        .open_uni()
        .await
        .expect("open")
        .await
        .expect("uni");
    let (_tx, write_state) = spawn_uni_send_bridge_on(runtime, send, None, None);

    // Both bridges are parked: one on the peer, one on its next command.
    let mark = report_mark();
    assert_eq!(crate::engine::for_tests().bridges.abort_owner(owner), 2);
    assert!(bounded("the reader ends", rx.recv()).await.is_none());
    bounded("the writer hears the abort", async {
        while write_state.fault().is_none() {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    })
    .await;
    assert_eq!(
        *read_fault.lock().unwrap(),
        Some(CLOSED),
        "an aborted read bridge leaves its reader the session-closed code"
    );
    assert_eq!(
        write_state.fault(),
        Some(CLOSED),
        "an aborted write bridge leaves its writer the session-closed code"
    );
    assert!(
        !reported_since(mark, panic_owner(&*read_fault))
            && !reported_since(mark, panic_owner(&*write_state)),
        "an abort is not a contained panic"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_write_bridge_dropped_before_its_first_poll_reports_the_session_closing() {
    let lb = loopback_pair_with(None).await;
    let send = lb
        .server
        .open_uni()
        .await
        .expect("open")
        .await
        .expect("uni");
    let (_tx, rx) = mpsc::channel(4);
    let state = WriteState::new(BridgeRuntime::server_for_tests(0));
    let mark = report_mark();
    // What an abort does to a task that has not run yet.
    drop(run_write_bridge(send, rx, Arc::clone(&state)));
    assert_eq!(
        state.fault(),
        Some(StreamFault::Code("E_SESSION_CLOSED")),
        "a write bridge dropped unpolled leaves its writer the session-closed code"
    );
    assert!(
        !reported_since(mark, panic_owner(&*state)),
        "an abort is not a contained panic"
    );
}
