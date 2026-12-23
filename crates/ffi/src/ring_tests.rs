use super::*;
use std::future::{pending, ready};
use std::sync::atomic::AtomicUsize;
use tokio::sync::oneshot;

#[derive(Debug, PartialEq, Eq)]
enum Value {
    Own(u32),
    Ended(Ending),
}

fn ring(capacity: u32) -> Arc<Ring<Value>> {
    Ring::new(capacity, Value::Ended, None)
}

fn collect(ring: &Ring<Value>, max: usize) -> Vec<(u64, Value)> {
    let mut all = Vec::new();
    let taken = ring.wait(max, 0, |done| all.push((done.user, done.value)));
    assert_eq!(taken.unwrap_or(0), all.len());
    all
}

/// Fails instead of hanging if `run` does not end.
fn within<R: Send + 'static>(run: impl FnOnce() -> R + Send + 'static) -> R {
    let (done, wait) = std::sync::mpsc::channel();
    std::thread::spawn(move || done.send(run()));
    let limit = Duration::from_secs(10);
    let Ok(ran) = wait.recv_timeout(limit) else {
        unreachable!("it hung or panicked");
    };
    ran
}

#[test]
fn an_operation_that_is_ready_completes_in_its_submit() {
    let ring = ring(2);
    let place = ring.reserve().unwrap();
    let op = place.op();
    assert!(place.start(7, ready(Value::Own(1))).is_none());
    assert!(!ring.cancel(op), "too late");
    let mut seen = Vec::new();
    ring.wait(8, 0, |done| seen.push(done)).unwrap();
    let value = Value::Own(1);
    assert_eq!(seen, [Finished { op, user: 7, value }]);
    assert_eq!(collect(&ring, 8), []);
}

#[test]
fn a_full_queue_refuses_until_a_completion_is_collected() {
    let ring = ring(1);
    ring.reserve().unwrap().start(1, ready(Value::Own(1)));
    assert_eq!(ring.reserve().err(), Some(Refused::Full));
    assert_eq!(collect(&ring, 8).len(), 1);
    let unused = ring.reserve().unwrap();
    drop(unused);
    assert_eq!(collect(&ring, 8), [], "an unused reservation says nothing");
    assert!(ring.reserve().is_ok());
}

#[tokio::test]
async fn a_pending_operation_completes_through_its_driver() {
    let ring = ring(1);
    let (send, receive) = oneshot::channel();
    let task = async move { Value::Own(receive.await.unwrap()) };
    let driver = ring.reserve().unwrap().start(3, task).unwrap();
    let driving = tokio::spawn(driver);
    tokio::task::yield_now().await;
    assert_eq!(collect(&ring, 8), []);
    send.send(9).unwrap();
    driving.await.unwrap();
    assert_eq!(collect(&ring, 8), [(3, Value::Own(9))]);
}

#[tokio::test]
async fn a_cancel_ends_the_operation_once_and_frees_its_driver() {
    let ring = ring(1);
    let held = Arc::new(());
    let kept = Arc::clone(&held);
    let place = ring.reserve().unwrap();
    let op = place.op();
    let task = async move {
        let _kept = kept;
        pending().await
    };
    let driving = tokio::spawn(place.start(4, task).unwrap());
    tokio::task::yield_now().await;
    assert!(ring.cancel(op));
    assert!(!ring.cancel(op));
    assert_eq!(Arc::strong_count(&held), 1, "the task is gone at once");
    driving.await.unwrap();
    assert_eq!(collect(&ring, 8), [(4, Value::Ended(Ending::Cancelled))]);
    ring.reserve().unwrap().start(5, ready(Value::Own(5)));
    assert!(!ring.cancel(op), "the slot's next operation is another one");
    assert_eq!(collect(&ring, 8), [(5, Value::Own(5))]);
}

#[test]
fn an_operation_whose_runtime_stops_still_completes() {
    let ring = ring(1);
    drop(ring.reserve().unwrap().start(1, pending()));
    let ended = Value::Ended(Ending::EngineStopped);
    assert_eq!(collect(&ring, 8), [(1, ended)]);
}

#[test]
fn ending_the_queue_completes_all_but_the_spared_operation() {
    let ring = ring(4);
    let _first = ring.reserve().unwrap().start(1, pending());
    let spared = ring.reserve().unwrap();
    let op = spared.op();
    let _spared = spared.start(2, pending());
    let late = ring.reserve().unwrap();
    ring.end(Ending::EngineStopped, Some(op));
    ring.end(Ending::QueueClosed, Some(op));
    let refused = Refused::Ended(Ending::EngineStopped);
    assert_eq!(ring.reserve().err(), Some(refused));
    assert!(late.start(3, pending()).is_none());
    let ended = || Value::Ended(Ending::EngineStopped);
    assert_eq!(collect(&ring, 8), [(1, ended()), (3, ended())]);
    assert!(ring.cancel(op));
    assert_eq!(collect(&ring, 8).len(), 1);
    assert_eq!(ring.wait(8, -1, |_| {}), None, "nothing more will come");
}

#[test]
fn a_waiter_sleeps_until_something_completes_or_the_queue_ends() {
    let ring = ring(2);
    let start = Instant::now();
    assert_eq!(ring.wait(8, 30, |_| {}), Some(0));
    assert!(start.elapsed() >= Duration::from_millis(30));

    let waiting = Arc::clone(&ring);
    let waiter = std::thread::spawn(move || within(move || waiting.wait(8, -1, |_| {})));
    std::thread::sleep(Duration::from_millis(20));
    ring.reserve().unwrap().start(1, ready(Value::Own(1)));
    assert_eq!(waiter.join().unwrap(), Some(1));

    let unused = ring.reserve().unwrap();
    let waiting = Arc::clone(&ring);
    let waiter = std::thread::spawn(move || within(move || waiting.wait(8, -1, |_| {})));
    ring.end(Ending::QueueClosed, None);
    std::thread::sleep(Duration::from_millis(20));
    drop(unused);
    assert_eq!(waiter.join().unwrap(), None);
}

#[test]
fn the_wake_function_runs_when_the_queue_stops_being_empty() {
    let calls = Arc::new(AtomicUsize::new(0));
    let counted = Arc::clone(&calls);
    let wake: Wake = Box::new(move || {
        counted.fetch_add(1, Ordering::SeqCst);
    });
    let ring = Ring::new(4, Value::Ended, Some(wake));
    let submit = || ring.reserve().unwrap().start(0, ready(Value::Own(0)));
    submit();
    submit();
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_eq!(collect(&ring, 1).len(), 1);
    submit();
    assert_eq!(calls.load(Ordering::SeqCst), 1, "it was not drained");
    assert_eq!(collect(&ring, 8).len(), 2);
    submit();
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    assert_eq!(collect(&ring, 8).len(), 1);
    ring.silence();
    submit();
    assert_eq!(calls.load(Ordering::SeqCst), 2);
}

#[test]
fn one_wait_hands_over_a_bounded_number() {
    let ring = ring(100);
    for user in 0..100 {
        ring.reserve().unwrap().start(user, ready(Value::Own(0)));
    }
    assert_eq!(collect(&ring, 1000).len(), MOST_AT_ONCE);
    let rest: Vec<_> = collect(&ring, 1000).into_iter().map(|(u, _)| u).collect();
    assert_eq!(rest, (64..100).collect::<Vec<_>>(), "in completion order");
}
