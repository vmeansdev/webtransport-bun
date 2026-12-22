//! A sink producer whose owner can synchronously revoke its ring.
//!
//! Stop alone is insufficient: even a stopped sink writes a terminal record.
//! Cleanup must drop the future before the host frees the memory. The mutex
//! spans one poll only. Fire stop first so a continuously readable peer
//! cannot prolong that poll. No wait for Tokio to schedule another poll.

use crate::stream_sink::SinkStop;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex, PoisonError};
use std::task::{Context, Poll, Waker};

type Task = Pin<Box<dyn Future<Output = ()> + Send>>;

#[derive(Default)]
struct State {
    task: Option<Task>,
    waiting: Option<Waker>,
}

#[derive(Default)]
pub(crate) struct Producer {
    state: Mutex<State>,
    stop: Arc<SinkStop>,
}

impl Producer {
    pub(crate) fn stop_signal(&self) -> Arc<SinkStop> {
        Arc::clone(&self.stop)
    }

    pub(crate) fn start(
        self: &Arc<Self>,
        task: impl Future<Output = ()> + Send + 'static,
    ) -> Driver {
        self.state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .task = Some(Box::pin(task));
        Driver(Arc::clone(self))
    }

    pub(crate) fn cancel(&self) {
        self.stop.fire();
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        // Keep the lock until the ring and its exit guard are gone, even
        // when cancellation races runtime shutdown dropping the driver.
        drop(state.task.take());
        let waiting = state.waiting.take();
        drop(state);
        if let Some(waiting) = waiting {
            waiting.wake();
        }
    }
}

pub(crate) struct Driver(Arc<Producer>);

impl Future for Driver {
    type Output = ();

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<()> {
        let mut state = self.0.state.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(task) = state.task.as_mut() else {
            return Poll::Ready(());
        };
        if task.as_mut().poll(cx).is_ready() {
            state.task = None;
            state.waiting = None;
            Poll::Ready(())
        } else {
            state.waiting = Some(cx.waker().clone());
            Poll::Pending
        }
    }
}

impl Drop for Driver {
    fn drop(&mut self) {
        self.0.cancel();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::stream_sink::SinkExitGuard;
    use std::time::Duration;

    #[tokio::test]
    async fn cancellation_reclaims_parked_writer_and_wakes_driver() {
        let producer = Arc::new(Producer::default());
        let exited = Arc::new(SinkStop::new());
        let guard = SinkExitGuard::new(exited.clone(), || {});
        let (ready, parked) = tokio::sync::oneshot::channel();
        let driver = tokio::spawn(producer.start(async move {
            let _guard = guard;
            ready.send(()).expect("receiver");
            std::future::pending::<()>().await;
        }));
        let limit = Duration::from_secs(3);
        tokio::time::timeout(limit, parked)
            .await
            .expect("poll")
            .expect("ready");
        assert!(!exited.fired());
        producer.cancel();
        assert!(exited.fired());
        tokio::time::timeout(limit, driver)
            .await
            .expect("wake")
            .expect("driver");
    }

    #[test]
    fn cancellation_synchronizes_with_an_active_poll() {
        let producer = Arc::new(Producer::default());
        let stop = producer.stop_signal();
        let exited = Arc::new(SinkStop::new());
        let guard = SinkExitGuard::new(exited.clone(), || {});
        let (entered, poll_started) = std::sync::mpsc::channel();
        let mut driver = Box::pin(producer.start(async move {
            let _guard = guard;
            entered.send(()).expect("receiver");
            let deadline = std::time::Instant::now() + Duration::from_secs(5);
            while !stop.fired() {
                assert!(
                    std::time::Instant::now() < deadline,
                    "stop did not precede the fence"
                );
                std::thread::yield_now();
            }
            std::future::pending::<()>().await;
        }));
        let poller = std::thread::spawn(move || {
            assert!(
                driver
                    .as_mut()
                    .poll(&mut Context::from_waker(Waker::noop()))
                    .is_pending()
            );
            driver
        });
        poll_started
            .recv_timeout(Duration::from_secs(5))
            .expect("writer entered");
        producer.cancel();
        assert!(exited.fired(), "cleanup returned with the writer alive");
        let mut driver = poller.join().expect("poll");
        assert!(
            driver
                .as_mut()
                .poll(&mut Context::from_waker(Waker::noop()))
                .is_ready()
        );
    }

    #[test]
    fn cancellation_before_first_poll_never_enters_writer() {
        let producer = Arc::new(Producer::default());
        let exited = Arc::new(SinkStop::new());
        let guard = SinkExitGuard::new(exited.clone(), || {});
        let mut driver = Box::pin(producer.start(async move {
            let _guard = guard;
            panic!("writer polled after teardown");
        }));
        producer.cancel();
        assert!(exited.fired());
        assert!(
            driver
                .as_mut()
                .poll(&mut Context::from_waker(Waker::noop()))
                .is_ready()
        );
    }
}
