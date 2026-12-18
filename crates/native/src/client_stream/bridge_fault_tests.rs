//! What a bridged read reports once the receive bridge has ended: the fault
//! the bridge recorded, read from the slot the bridge start installed.

use super::client_stream_tests::{loopback_pair_with, server_slot, Loopback};
use super::*;
use crate::stream_fault::StreamFault;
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
    assert_eq!(err.reason, StreamFault::PeerReset(42).message());
}
