use std::sync::{Arc, Mutex, MutexGuard};
use tokio::sync::mpsc;

/// Something the application asked the driver to send on the session's behalf.
#[derive(Debug)]
pub(super) enum SessionCommand {
    /// Terminate the session, telling the peer why.
    Close { error_code: u32, reason: String },

    /// Tell the peer the session is going away soon, without ending it.
    Drain,

    /// Tell the peer not to open any further session on this connection.
    GoAway,
}

// Each kind has a slot. A pending drain can be repeated after it is taken;
// GOAWAY and close are each accepted once for the lifetime of the connection.
#[derive(Debug, Default)]
struct CommandState {
    drain_pending: bool,
    goaway_requested: bool,
    closed: bool,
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
    pub(super) fn channel() -> (Self, SessionCommandReceiver) {
        let (sender, receiver) = mpsc::channel(3);
        let state = Arc::<Mutex<CommandState>>::default();
        (
            Self {
                sender,
                state: Arc::clone(&state),
            },
            SessionCommandReceiver { receiver, state },
        )
    }

    pub(super) fn drain(&self) {
        let mut state = CommandState::lock(&self.state);
        if !state.closed && !state.drain_pending {
            state.drain_pending = true;
            self.enqueue(SessionCommand::Drain);
        }
    }

    pub(super) fn goaway(&self) {
        let mut state = CommandState::lock(&self.state);
        if !state.closed && !state.goaway_requested {
            state.goaway_requested = true;
            self.enqueue(SessionCommand::GoAway);
        }
    }

    pub(super) fn close(&self, error_code: u32, reason: &str) {
        let mut state = CommandState::lock(&self.state);
        if !state.closed {
            state.closed = true;
            self.enqueue(SessionCommand::Close {
                error_code,
                reason: reason.to_owned(),
            });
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
    use std::time::Duration;
    use tokio::time::timeout;

    async fn receive(receiver: &mut SessionCommandReceiver) -> Option<SessionCommand> {
        timeout(Duration::from_secs(1), receiver.recv())
            .await
            .expect("session command receive timed out")
    }

    #[tokio::test]
    async fn repeated_drains_leave_room_for_goaway_and_first_close_in_order() {
        let (commands, mut receiver) = SessionCommands::channel();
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
            matches!(receive(&mut receiver).await, Some(SessionCommand::Close { error_code: 42, reason }) if reason == "finished")
        );
        assert!(receive(&mut receiver).await.is_none());
    }

    #[tokio::test]
    async fn repeated_goaways_leave_room_for_drain_and_close_in_order() {
        let (commands, mut receiver) = SessionCommands::channel();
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
            matches!(receive(&mut receiver).await, Some(SessionCommand::Close { error_code: 7, reason }) if reason == "finished")
        );
        assert!(receive(&mut receiver).await.is_none());
    }

    #[tokio::test]
    async fn only_drain_can_be_repeated_after_dequeue_and_before_close() {
        let (commands, mut receiver) = SessionCommands::channel();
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
            matches!(receive(&mut receiver).await, Some(SessionCommand::Close { error_code: 7, reason }) if reason == "first")
        );
        commands.close(8, "after delivery");
        drop(commands);
        assert!(receive(&mut receiver).await.is_none());
    }
}
