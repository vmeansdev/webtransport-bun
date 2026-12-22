//! A stream call's future owns the handle's core, so it runs to its end
//! after the host finalizes the handle (a Node worker terminated with the
//! call in flight), where an `async fn(&self)` read the freed handle.

use super::*;
use std::time::Duration;
use tokio::sync::{mpsc, oneshot};
use tokio::time::timeout;

const SETTLES: Duration = Duration::from_secs(5);

#[tokio::test]
async fn a_pending_read_outlives_its_handle() {
    let (tx, read_rx) = mpsc::channel::<StreamChunk>(STREAM_CHANNEL_CAPACITY);
    let (write_tx, _write_rx) = mpsc::channel::<StreamCmd>(STREAM_CHANNEL_CAPACITY);
    let handle = ClientBidiStreamHandle::new(read_rx, write_tx, oneshot::channel().0);
    let core = handle.core();
    let read = tokio::spawn(async move { core.read_inner().await });
    tokio::task::yield_now().await;
    assert!(!read.is_finished(), "no data yet");
    drop(handle);
    tx.send(StreamChunk::new(b"late".to_vec(), None, 0))
        .await
        .expect("the reader is alive");
    let payload = timeout(SETTLES, read)
        .await
        .expect("settles")
        .expect("no panic")
        .expect("read")
        .expect("data");
    assert_eq!(payload.into_vec(), b"late");
}

#[tokio::test]
async fn a_pending_uni_read_ends_with_its_stream_after_its_handle() {
    let (tx, read_rx) = mpsc::channel::<StreamChunk>(STREAM_CHANNEL_CAPACITY);
    let handle = ClientUniRecvHandle::new(read_rx, oneshot::channel().0);
    let core = handle.core();
    let read = tokio::spawn(async move { core.read_batch_inner(1024).await });
    tokio::task::yield_now().await;
    drop(handle);
    drop(tx);
    let end = timeout(SETTLES, read)
        .await
        .expect("settles")
        .expect("no panic")
        .expect("read");
    assert!(end.is_none(), "the end of the stream, not data");
}

#[tokio::test]
async fn a_pending_write_settles_with_its_error_after_its_handle() {
    let (tx, rx) = mpsc::channel::<StreamCmd>(STREAM_CHANNEL_CAPACITY);
    for _ in 0..STREAM_CHANNEL_CAPACITY {
        tx.try_send(StreamCmd::Finish)
            .map_err(|_| ())
            .expect("fill the queue");
    }
    let handle = ClientUniSendHandle::new_with_budget(tx, None);
    let core = handle.core();
    let write = tokio::spawn(async move { core.write_bytes(vec![1; 16]).await });
    tokio::task::yield_now().await;
    assert!(!write.is_finished(), "waits for room in the queue");
    drop(handle);
    // The bridge goes: the write ends with the half's error, not a hang.
    drop(rx);
    let outcome = timeout(SETTLES, write)
        .await
        .expect("settles")
        .expect("no panic");
    assert_eq!(outcome.unwrap_err().to_string(), "E_STREAM_RESET");
}

#[tokio::test]
async fn a_pending_finish_resolves_after_its_handle() {
    let (read_tx, read_rx) = mpsc::channel::<StreamChunk>(1);
    let (write_tx, mut write_rx) = mpsc::channel::<StreamCmd>(STREAM_CHANNEL_CAPACITY);
    let handle = ClientBidiStreamHandle::new(read_rx, write_tx, oneshot::channel().0);
    let core = handle.core();
    let finish = tokio::spawn(async move { core.finish_wait_inner().await });
    let Some(StreamCmd::FinishWithAck(ack)) = timeout(SETTLES, write_rx.recv())
        .await
        .expect("the FIN is queued")
    else {
        panic!("a FIN with an acknowledgment");
    };
    drop(handle);
    ack.send(Ok(())).expect("the finish waits");
    timeout(SETTLES, finish)
        .await
        .expect("settles")
        .expect("no panic")
        .expect("acknowledged");
    drop(read_tx);
}
