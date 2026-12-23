//! The queue under a scheduler that picks which thread goes next at every
//! lock and atomic: `cargo test -p webtransport-ffi --features model`.

use super::*;
use shuttle::sync::Mutex as ModelMutex;
use shuttle::thread;

const RUNS: usize = 20_000;

#[derive(Debug, PartialEq, Eq, Clone, Copy)]
enum Value {
    Own,
    Ended(Ending),
}

/// Pending until [`Gate::open`], like an operation waiting for the peer.
#[derive(Default)]
struct Gate(ModelMutex<(bool, Option<Waker>)>);

impl Gate {
    fn open(&self) {
        let waker = {
            let mut gate = self.0.lock().unwrap();
            gate.0 = true;
            gate.1.take()
        };
        if let Some(waker) = waker {
            waker.wake();
        }
    }

    async fn passed(self: Arc<Self>) -> Value {
        std::future::poll_fn(move |cx| {
            let mut gate = self.0.lock().unwrap();
            if gate.0 {
                return Poll::Ready(Value::Own);
            }
            gate.1 = Some(cx.waker().clone());
            Poll::Pending
        })
        .await
    }
}

/// Submits one gated operation and gives its id and the thread driving it.
fn submit(ring: &Arc<Ring<Value>>, gate: &Arc<Gate>) -> (u64, Option<thread::JoinHandle<()>>) {
    let place = ring.reserve().unwrap();
    let op = place.op();
    let driver = place.start(op, Arc::clone(gate).passed());
    let drive = |driver| thread::spawn(move || shuttle::future::block_on(driver));
    (op, driver.map(drive))
}

fn drain(ring: &Ring<Value>) -> Vec<Value> {
    let mut all = Vec::new();
    while ring.wait(8, 0, |done| all.push(done.value)) > Some(0) {}
    all
}

#[test]
fn a_cancel_and_a_completion_give_one_result_between_them() {
    shuttle::check_random(
        || {
            let ring = Ring::new(1, Value::Ended, None);
            let gate = Arc::new(Gate::default());
            let (op, driving) = submit(&ring, &gate);
            let canceller = {
                let ring = Arc::clone(&ring);
                thread::spawn(move || ring.cancel(op))
            };
            gate.open();
            let cancelled = canceller.join().unwrap();
            driving.map(|d| d.join().unwrap());
            let expected = if cancelled {
                Value::Ended(Ending::Cancelled)
            } else {
                Value::Own
            };
            assert_eq!(drain(&ring), [expected]);
            assert!(ring.reserve().is_ok(), "the slot is free again");
        },
        RUNS,
    );
}

#[test]
fn an_end_racing_a_submit_leaves_nothing_running() {
    shuttle::check_random(
        || {
            let ring = Ring::new(2, Value::Ended, None);
            let ender = {
                let ring = Arc::clone(&ring);
                thread::spawn(move || ring.end(Ending::QueueClosed, None))
            };
            let submitted = ring.reserve().map(|place| {
                let driver = place.start(1, std::future::pending());
                driver.map(|d| thread::spawn(move || shuttle::future::block_on(d)))
            });
            ender.join().unwrap();
            let ended = Value::Ended(Ending::QueueClosed);
            match submitted {
                Err(refused) => {
                    assert_eq!(refused, Refused::Ended(Ending::QueueClosed));
                    assert_eq!(drain(&ring), []);
                }
                Ok(driving) => {
                    driving.map(|d| d.join().unwrap());
                    assert_eq!(drain(&ring), [ended]);
                }
            }
            assert_eq!(ring.wait(8, -1, |_| {}), None);
        },
        RUNS,
    );
}

#[test]
fn waiters_get_every_completion_and_leave_when_the_queue_ends() {
    shuttle::check_random(
        || {
            let ring = Ring::new(2, Value::Ended, None);
            let gate = Arc::new(Gate::default());
            let waiters: Vec<_> = (0..2)
                .map(|_| {
                    let ring = Arc::clone(&ring);
                    thread::spawn(move || {
                        let mut got = 0;
                        while let Some(count) = ring.wait(1, -1, |_| {}) {
                            got += count;
                        }
                        got
                    })
                })
                .collect();
            let driving = [submit(&ring, &gate).1, submit(&ring, &gate).1];
            gate.open();
            ring.end(Ending::QueueClosed, None);
            let got: usize = waiters.into_iter().map(|w| w.join().unwrap()).sum();
            assert_eq!(got, 2, "each operation is handed over once");
            for driver in driving.into_iter().flatten() {
                driver.join().unwrap();
            }
        },
        RUNS,
    );
}

#[test]
fn an_empty_queue_that_fills_always_wakes_its_event_loop() {
    shuttle::check_random(
        || {
            let calls = Arc::new(ModelMutex::new(0));
            let counted = Arc::clone(&calls);
            let wake: Wake = Box::new(move || *counted.lock().unwrap() += 1);
            let ring = Ring::new(2, Value::Ended, Some(wake));
            let submitters: Vec<_> = (0..2)
                .map(|_| {
                    let ring = Arc::clone(&ring);
                    thread::spawn(move || {
                        ring.reserve()
                            .unwrap()
                            .start(0, std::future::ready(Value::Own));
                    })
                })
                .collect();
            // An event loop: drains only after a wake it has not served yet.
            let (mut served, mut got) = (0, 0);
            while got < 2 {
                let wakes = *calls.lock().unwrap();
                if wakes == served {
                    thread::yield_now();
                    continue;
                }
                served = wakes;
                got += drain(&ring).len();
            }
            submitters.into_iter().for_each(|s| s.join().unwrap());
        },
        RUNS,
    );
}
