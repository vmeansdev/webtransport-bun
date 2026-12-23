//! The wait for an answer to a request sent through a queue.

use tokio::sync::{mpsc, oneshot};

/// The answer to a request already sent into `queue`, or `None` once the
/// queue's reader is gone without one.
///
/// Waiting on `reply` alone can hang. A send that took its place in the queue
/// just before the reader was dropped still puts its request in, after the
/// reader emptied the queue, and tokio keeps that request, with its reply
/// slot, for as long as any sender lives.
///
/// The reader must answer what it took before it closes the queue, or answer
/// with nothing the caller cannot learn from a `None`.
pub(crate) async fn queued_reply<Q, R>(
    queue: &mpsc::Sender<Q>,
    mut reply: oneshot::Receiver<R>,
) -> Option<R> {
    tokio::select! {
        biased;
        answer = &mut reply => answer.ok(),
        () = queue.closed() => reply.try_recv().ok(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    async fn answered<Q, R>(queue: &mpsc::Sender<Q>, reply: oneshot::Receiver<R>) -> Option<R> {
        tokio::time::timeout(Duration::from_secs(3), queued_reply(queue, reply))
            .await
            .expect("the wait ends with the queue's reader")
    }

    #[tokio::test]
    async fn a_request_that_lands_after_its_reader_left_is_not_waited_for() {
        let (queue, reader) = mpsc::channel(1);
        let (slot, reply) = oneshot::channel::<()>();
        let place = queue.reserve().await.expect("room");
        drop(reader);
        place.send(slot);
        assert_eq!(answered(&queue, reply).await, None);
    }

    #[tokio::test]
    async fn an_answer_given_before_the_reader_left_is_kept() {
        let (queue, mut reader) = mpsc::channel(1);
        let (slot, reply) = oneshot::channel();
        queue.send(slot).await.expect("queued");
        let answer = async {
            tokio::task::yield_now().await;
            reader
                .recv()
                .await
                .expect("a request")
                .send(7)
                .expect("heard");
            drop(reader);
        };
        let (got, ()) = tokio::join!(answered(&queue, reply), answer);
        assert_eq!(got, Some(7));
    }
}
