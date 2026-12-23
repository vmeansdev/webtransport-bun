use super::*;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::task::Wake;
use tokio::sync::oneshot;

#[derive(Default)]
struct Wakes(AtomicUsize);

impl Wake for Wakes {
    fn wake(self: Arc<Self>) {
        self.0.fetch_add(1, Ordering::SeqCst);
    }
}

type Given = Arc<Mutex<Vec<Vec<u8>>>>;

/// A read that gets what is sent, and where its bytes go if it is cancelled.
fn read() -> (oneshot::Sender<Vec<u8>>, Arc<Operation>, Given) {
    let (sender, receiver) = oneshot::channel();
    let given = Given::default();
    let back = Arc::clone(&given);
    let work = async move { Ok(Gift::Bytes(receiver.await.ok())) };
    let operation = Operation::returning(&Handle::current(), work, move |gift| {
        if let Gift::Bytes(Some(bytes)) = gift {
            back.lock().push(bytes);
        }
    });
    (sender, operation, given)
}

fn poll(operation: &Operation, wakes: &Arc<Wakes>) -> bool {
    let waker = Waker::from(Arc::clone(wakes));
    operation.poll(&mut Context::from_waker(&waker)).is_ready()
}

#[tokio::test]
async fn a_result_is_taken_once_and_not_given_back() {
    let (sender, operation, given) = read();
    assert!(matches!(
        operation.take_bytes(),
        Err(WebTransportError::WouldBlock)
    ));
    sender.send(vec![1]).unwrap();
    operation.wait().await;
    assert!(operation.is_done());
    assert_eq!(operation.take_bytes().unwrap(), Some(vec![1]));
    assert!(matches!(
        operation.take_bytes(),
        Err(WebTransportError::Cancelled)
    ));
    drop(operation);
    assert!(given.lock().is_empty());
}

#[tokio::test]
async fn a_result_nobody_took_is_given_back() {
    for cancel in [true, false] {
        let (sender, operation, given) = read();
        sender.send(vec![1]).unwrap();
        assert!(poll(&operation, &Arc::default()));
        if cancel {
            operation.cancel();
            assert!(matches!(
                operation.take_bytes(),
                Err(WebTransportError::Cancelled)
            ));
        }
        drop(operation);
        assert_eq!(*given.lock(), [vec![1]]);
    }
}

#[tokio::test]
async fn a_cancel_wakes_the_waiter_and_drops_the_work() {
    let (sender, operation, _) = read();
    let wakes = Arc::new(Wakes::default());
    assert!(!poll(&operation, &wakes));
    operation.cancel();
    assert_eq!(wakes.0.load(Ordering::SeqCst), 1);
    assert!(poll(&operation, &wakes));
    assert!(sender.is_closed());
}

#[tokio::test]
async fn what_is_given_back_wakes_one_that_already_waits() {
    let returned = Arc::new(crate::returned::Returned::default());
    let waiting = {
        let returned = Arc::clone(&returned);
        tokio::spawn(async move { returned.or(std::future::pending()).await })
    };
    tokio::task::yield_now().await;
    returned.give(5);
    assert_eq!(waiting.await.unwrap(), Some(5));
    returned.give(6);
    assert_eq!(returned.or(async { Some(7) }).await, Some(6));
    assert_eq!(returned.or(async { Some(7) }).await, Some(7));
}
