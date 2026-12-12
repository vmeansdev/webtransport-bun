use std::sync::Mutex;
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

#[derive(Debug)]
pub(super) struct SessionCommands {
    advisories: mpsc::Sender<SessionCommand>,
    close_slot: Mutex<Option<mpsc::OwnedPermit<SessionCommand>>>,
}

impl SessionCommands {
    pub(super) fn channel() -> (Self, mpsc::Receiver<SessionCommand>) {
        const ADVISORY_CAPACITY: usize = 4;
        let (advisories, receiver) = mpsc::channel(ADVISORY_CAPACITY + 1);
        // Reserve capacity before publishing the sender. A permit takes its
        // place in the FIFO when sent, after any advisories already accepted.
        let close_slot = advisories
            .clone()
            .try_reserve_owned()
            .expect("fresh session command channel has a free close slot");
        (
            Self {
                advisories,
                close_slot: Mutex::new(Some(close_slot)),
            },
            receiver,
        )
    }

    pub(super) fn drain(&self) {
        let _ = self.advisories.try_send(SessionCommand::Drain);
    }

    pub(super) fn goaway(&self) {
        let _ = self.advisories.try_send(SessionCommand::GoAway);
    }

    pub(super) fn close(&self, error_code: u32, reason: &str) {
        let slot = self
            .close_slot
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take();
        if let Some(slot) = slot {
            slot.send(SessionCommand::Close {
                error_code,
                reason: reason.to_owned(),
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::sync::mpsc::error::TryRecvError;

    #[test]
    fn four_accepted_advisories_keep_their_order_before_close() {
        let (commands, mut receiver) = SessionCommands::channel();
        commands.drain();
        commands.goaway();
        commands.goaway();
        commands.drain();
        assert_eq!(commands.advisories.capacity(), 0);

        commands.close(42, "finished");
        assert!(matches!(receiver.try_recv(), Ok(SessionCommand::Drain)));
        assert!(matches!(receiver.try_recv(), Ok(SessionCommand::GoAway)));
        assert!(matches!(receiver.try_recv(), Ok(SessionCommand::GoAway)));
        assert!(matches!(receiver.try_recv(), Ok(SessionCommand::Drain)));
        assert!(
            matches!(receiver.try_recv(), Ok(SessionCommand::Close { error_code: 42, reason }) if reason == "finished")
        );
        assert!(matches!(receiver.try_recv(), Err(TryRecvError::Empty)));
    }

    #[test]
    fn first_close_keeps_its_code_and_reason_across_repeated_calls() {
        let (commands, mut receiver) = SessionCommands::channel();
        commands.close(7, "first");
        commands.close(8, "before delivery");
        assert!(
            matches!(receiver.try_recv(), Ok(SessionCommand::Close { error_code: 7, reason }) if reason == "first")
        );
        commands.close(9, "after delivery");
        assert!(matches!(receiver.try_recv(), Err(TryRecvError::Empty)));
    }

    #[test]
    fn dropping_the_sender_releases_the_unused_close_slot() {
        let (commands, mut receiver) = SessionCommands::channel();
        drop(commands);
        assert!(matches!(
            receiver.try_recv(),
            Err(TryRecvError::Disconnected)
        ));
    }
}
