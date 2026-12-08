use super::spawn_event_batcher;
use std::sync::{Arc, Mutex};

type Delivered = Arc<Mutex<Vec<Vec<u32>>>>;

/// A delivery that records batches and signals when the batcher drops it.
fn recorder() -> (
    Delivered,
    tokio::sync::oneshot::Receiver<()>,
    impl FnMut(Vec<u32>) + Send + 'static,
) {
    let delivered: Delivered = Arc::default();
    let (dropped_tx, dropped_rx) = tokio::sync::oneshot::channel::<()>();
    let sink = Arc::clone(&delivered);
    let deliver = move |batch: Vec<u32>| {
        let _held_until_the_task_ends = &dropped_tx;
        sink.lock().unwrap().push(batch);
    };
    (delivered, dropped_rx, deliver)
}

#[tokio::test]
async fn the_task_flushes_what_is_queued_and_ends_when_every_sender_drops() {
    let (delivered, dropped, deliver) = recorder();
    let tx = spawn_event_batcher(&tokio::runtime::Handle::current(), 8, 2, 10_000, deliver);
    let second = tx.clone();
    for n in 1..=5 {
        tx.try_send(n).unwrap();
    }
    drop(tx);
    drop(second);
    // The flush interval is far away: only the senders dropping can end it.
    tokio::time::timeout(std::time::Duration::from_secs(2), dropped)
        .await
        .expect("the batcher ended and released its delivery")
        .unwrap_err();
    let batches = delivered.lock().unwrap().clone();
    assert!(
        batches.iter().all(|b| !b.is_empty() && b.len() <= 2),
        "{batches:?}"
    );
    assert_eq!(batches.concat(), vec![1, 2, 3, 4, 5]);
}

#[tokio::test]
async fn a_partial_batch_is_delivered_at_the_flush_interval() {
    let (delivered, _dropped, deliver) = recorder();
    let tx = spawn_event_batcher(&tokio::runtime::Handle::current(), 8, 32, 10, deliver);
    tx.try_send(7).unwrap();
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(2);
    while delivered.lock().unwrap().is_empty() {
        assert!(tokio::time::Instant::now() < deadline, "no flush");
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    assert_eq!(delivered.lock().unwrap().concat(), vec![7]);
    drop(tx);
}

#[test]
fn the_channel_holds_exactly_its_capacity() {
    let (_delivered, _dropped, deliver) = recorder();
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .unwrap();
    // Spawned on a runtime nobody drives, so nothing is drained.
    let tx = spawn_event_batcher(rt.handle(), 3, 32, 10, deliver);
    for n in 0..3 {
        tx.try_send(n).unwrap();
    }
    assert!(tx.try_send(3).is_err());
    drop(tx);
    drop(rt);
}
