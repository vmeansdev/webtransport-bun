use std::future::Future;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;
use tokio::sync::{mpsc, oneshot};
use tokio::time::{error::Elapsed, timeout_at, Instant};
use wtransport_proto::capsule::capsules::CloseWebTransportSession;

const CLOSE_FLUSH_TIMEOUT: Duration = Duration::from_secs(3);

pub(super) struct CloseDeadline(oneshot::Receiver<Instant>);

impl CloseDeadline {
    /// Keep polling the same worker after the first close arms its deadline.
    pub(super) async fn run<F: Future>(self, worker: F) -> Result<F::Output, Elapsed> {
        tokio::pin!(worker);
        tokio::select! {
            biased;
            result = &mut worker => Ok(result),
            Ok(deadline) = self.0 => timeout_at(deadline, worker).await,
        }
    }
}

/// Something the application asked the driver to send on the session's behalf.
#[derive(Debug)]
pub(super) enum SessionCommand {
    /// Terminate the session, telling the peer why.
    Close(Box<CloseWebTransportSession>),

    /// Tell the peer the session is going away soon, without ending it.
    Drain,

    /// Tell the peer not to open any further session on this connection.
    GoAway,
}

// Each kind has a slot. A pending drain can be repeated after it is taken;
// GOAWAY and close are each accepted once for the lifetime of the connection.
#[derive(Debug)]
struct CommandState {
    drain_pending: bool,
    goaway_requested: bool,
    first_close: Option<oneshot::Sender<Instant>>,
}

impl CommandState {
    fn lock(state: &Mutex<Self>) -> MutexGuard<'_, Self> {
        state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

#[derive(Debug)]
pub(super) struct SessionCommands {
    sender: mpsc::Sender<SessionCommand>,
    state: Arc<Mutex<CommandState>>,
}

pub(super) struct SessionCommandReceiver {
    receiver: mpsc::Receiver<SessionCommand>,
    state: Arc<Mutex<CommandState>>,
}

impl SessionCommands {
    pub(super) fn channel() -> (Self, SessionCommandReceiver, CloseDeadline) {
        let (sender, receiver) = mpsc::channel(3);
        let (first_close, deadline) = oneshot::channel();
        let state = Arc::new(Mutex::new(CommandState {
            drain_pending: false,
            goaway_requested: false,
            first_close: Some(first_close),
        }));
        (
            Self {
                sender,
                state: Arc::clone(&state),
            },
            SessionCommandReceiver { receiver, state },
            CloseDeadline(deadline),
        )
    }

    pub(super) fn drain(&self) {
        let mut state = CommandState::lock(&self.state);
        if state.first_close.is_some() && !state.drain_pending {
            state.drain_pending = true;
            self.enqueue(SessionCommand::Drain);
        }
    }

    pub(super) fn goaway(&self) {
        let mut state = CommandState::lock(&self.state);
        if state.first_close.is_some() && !state.goaway_requested {
            state.goaway_requested = true;
            self.enqueue(SessionCommand::GoAway);
        }
    }

    pub(super) fn close(&self, error_code: u32, reason: &str) {
        let mut state = CommandState::lock(&self.state);
        if let Some(first_close) = state.first_close.take() {
            let _ = first_close.send(Instant::now() + CLOSE_FLUSH_TIMEOUT);
            self.enqueue(SessionCommand::Close(Box::new(
                CloseWebTransportSession::new(error_code, reason),
            )));
        }
    }

    fn enqueue(&self, command: SessionCommand) {
        match self.sender.try_send(command) {
            Ok(()) | Err(mpsc::error::TrySendError::Closed(_)) => {}
            Err(mpsc::error::TrySendError::Full(_)) => {
                unreachable!("at most one command of each kind can be pending")
            }
        }
    }
}

impl SessionCommandReceiver {
    pub(super) async fn recv(&mut self) -> Option<SessionCommand> {
        let command = self.receiver.recv().await?;
        if matches!(command, SessionCommand::Drain) {
            CommandState::lock(&self.state).drain_pending = false;
        }
        Some(command)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::time::timeout;

    async fn receive(receiver: &mut SessionCommandReceiver) -> Option<SessionCommand> {
        timeout(Duration::from_secs(1), receiver.recv())
            .await
            .expect("session command receive timed out")
    }

    #[test]
    fn close_from_a_synchronous_caller_queues_a_bounded_reason_and_arms_the_deadline() {
        use wtransport_proto::capsule::capsules::MAX_REASON_LEN;

        let (commands, mut receiver, mut deadline) = SessionCommands::channel();
        let prefix = "a".repeat(MAX_REASON_LEN - 1);
        let before = Instant::now();
        commands.close(7, &format!("{prefix}€"));
        let after = Instant::now();
        let armed = deadline.0.try_recv().expect("synchronous close must arm");
        let budget = Duration::from_secs(3);
        assert!(
            (before + budget..=after + budget).contains(&armed),
            "three-second close budget"
        );
        let Ok(SessionCommand::Close(close)) = receiver.receiver.try_recv() else {
            panic!("expected close");
        };
        assert_eq!(close.reason(), prefix);
    }

    #[tokio::test(start_paused = true)]
    async fn first_close_interrupts_an_in_flight_drain_or_goaway() {
        let advisories = [
            SessionCommands::drain as fn(&SessionCommands),
            SessionCommands::goaway,
        ];
        for (index, request) in advisories.into_iter().enumerate() {
            let (commands, mut receiver, deadline) = SessionCommands::channel();
            request(&commands);
            let (entered, writing) = oneshot::channel();
            let (write, mut cancelled) = oneshot::channel::<()>();
            let task = tokio::spawn(deadline.run(async move {
                entered.send(receive(&mut receiver).await).unwrap();
                let _write = write;
                std::future::pending::<()>().await;
            }));
            let observed = timeout(Duration::from_secs(1), writing)
                .await
                .unwrap()
                .unwrap();
            assert!(
                matches!(
                    (index, observed),
                    (0, Some(SessionCommand::Drain)) | (1, Some(SessionCommand::GoAway))
                ),
                "requested advisory must be delivered unchanged"
            );

            // An advisory can outlive the close budget while the session is open.
            tokio::time::advance(CLOSE_FLUSH_TIMEOUT * 2).await;
            tokio::task::yield_now().await;
            assert!(!task.is_finished());
            let start = Instant::now();
            commands.close(7, "first");
            tokio::time::advance(Duration::from_secs(2)).await;
            commands.close(8, "repeat");
            assert!(!task.is_finished());
            let result = timeout(Duration::from_secs(2), task)
                .await
                .unwrap()
                .unwrap();
            assert!(result.is_err());
            assert_eq!(Instant::now() - start, CLOSE_FLUSH_TIMEOUT);
            assert!(matches!(
                cancelled.try_recv(),
                Err(oneshot::error::TryRecvError::Closed)
            ));
        }
    }

    #[tokio::test(start_paused = true)]
    async fn queued_close_capsule_writes_and_fin_share_the_first_deadline() {
        assert_eq!(
            CLOSE_FLUSH_TIMEOUT,
            Duration::from_secs(3),
            "queue and flush budget"
        );
        for write_completes in [false, true] {
            let (commands, mut receiver, deadline) = SessionCommands::channel();
            let start = Instant::now();
            commands.close(7, "done");
            tokio::time::advance(Duration::from_secs(1)).await;
            let result = timeout(
                Duration::from_secs(5),
                deadline.run(async {
                    let Some(SessionCommand::Close(close)) = receiver.recv().await else {
                        panic!("expected close");
                    };
                    assert_eq!(close.reason(), "done");
                    if write_completes {
                        tokio::time::sleep(Duration::from_secs(1)).await;
                    }
                    // Either the write is still pending, or FIN is waiting for its ACK.
                    std::future::pending::<()>().await;
                }),
            )
            .await
            .unwrap();
            assert!(result.is_err());
            assert_eq!(Instant::now() - start, CLOSE_FLUSH_TIMEOUT);
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_ready_worker_result_wins_at_the_close_deadline() {
        let (commands, _receiver, deadline) = SessionCommands::channel();
        commands.close(1, "local");
        tokio::time::advance(CLOSE_FLUSH_TIMEOUT).await;
        assert_eq!(
            deadline
                .run(std::future::ready("peer reason"))
                .await
                .unwrap(),
            "peer reason"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn dropping_the_mailbox_does_not_arm_a_deadline() {
        let (commands, receiver, deadline) = SessionCommands::channel();
        drop(commands);
        drop(receiver);
        let work = tokio::time::sleep(CLOSE_FLUSH_TIMEOUT * 2);
        timeout(CLOSE_FLUSH_TIMEOUT * 3, deadline.run(work))
            .await
            .unwrap()
            .unwrap();
    }

    #[tokio::test]
    async fn repeated_drains_leave_room_for_goaway_and_first_close_in_order() {
        let (commands, mut receiver, _) = SessionCommands::channel();
        for _ in 0..4 {
            commands.drain();
        }
        commands.goaway();
        commands.close(42, "finished");
        commands.close(43, "second");
        drop(commands);
        assert!(matches!(
            receive(&mut receiver).await,
            Some(SessionCommand::Drain)
        ));
        assert!(matches!(
            receive(&mut receiver).await,
            Some(SessionCommand::GoAway)
        ));
        assert!(
            matches!(receive(&mut receiver).await, Some(SessionCommand::Close(close)) if close.error_code().into_inner() == 42 && close.reason() == "finished")
        );
        assert!(receive(&mut receiver).await.is_none());
    }

    #[tokio::test]
    async fn repeated_goaways_leave_room_for_drain_and_close_in_order() {
        let (commands, mut receiver, _) = SessionCommands::channel();
        for _ in 0..4 {
            commands.goaway();
        }
        commands.drain();
        commands.close(7, "finished");
        drop(commands);
        assert!(matches!(
            receive(&mut receiver).await,
            Some(SessionCommand::GoAway)
        ));
        assert!(matches!(
            receive(&mut receiver).await,
            Some(SessionCommand::Drain)
        ));
        assert!(
            matches!(receive(&mut receiver).await, Some(SessionCommand::Close(close)) if close.error_code().into_inner() == 7 && close.reason() == "finished")
        );
        assert!(receive(&mut receiver).await.is_none());
    }

    #[tokio::test]
    async fn only_drain_can_be_repeated_after_dequeue_and_before_close() {
        let (commands, mut receiver, _) = SessionCommands::channel();
        commands.drain();
        commands.goaway();
        assert!(matches!(
            receive(&mut receiver).await,
            Some(SessionCommand::Drain)
        ));
        commands.drain();
        assert!(matches!(
            receive(&mut receiver).await,
            Some(SessionCommand::GoAway)
        ));
        commands.goaway();
        assert!(matches!(
            receive(&mut receiver).await,
            Some(SessionCommand::Drain)
        ));
        commands.close(7, "first");
        commands.drain();
        assert!(
            matches!(receive(&mut receiver).await, Some(SessionCommand::Close(close)) if close.error_code().into_inner() == 7 && close.reason() == "first")
        );
        commands.close(8, "after delivery");
        drop(commands);
        assert!(receive(&mut receiver).await.is_none());
    }
}
