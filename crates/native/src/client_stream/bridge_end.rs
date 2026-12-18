//! How a stream bridge that never reached its own end was let go.

use crate::stream_fault::{E_SESSION_CLOSED, StreamFault};

/// A panic unwinds through the bridge's drop. An abort at the server close
/// abort phase, or a runtime shutting down, drops it without one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Abandoned {
    Panicked,
    Cancelled,
}

impl Abandoned {
    /// Read inside the bridge's drop.
    pub(super) fn now() -> Self {
        if std::thread::panicking() {
            Self::Panicked
        } else {
            Self::Cancelled
        }
    }

    /// A cancelled bridge was dropped after its session closed. Its reader or
    /// writer gets what one more poll of the bridge would have reported.
    pub(super) fn fault(self) -> StreamFault {
        match self {
            Self::Panicked => StreamFault::Code("E_INTERNAL"),
            Self::Cancelled => StreamFault::Code(E_SESSION_CLOSED),
        }
    }

    /// Only a panic is reported. `owner` is the bridge's panic owner.
    pub(super) fn report(self, half: &str, owner: u64) {
        if self != Self::Panicked {
            return;
        }
        note_reported(owner);
        crate::runtime_events::report_stderr!(
            "webtransport-native: stream {half} task panicked (contained)"
        );
    }
}

#[cfg(not(test))]
fn note_reported(_owner: u64) {}

/// The panic owners of every bridge that reported a contained panic.
#[cfg(test)]
static REPORTED: std::sync::Mutex<Vec<u64>> = std::sync::Mutex::new(Vec::new());

#[cfg(test)]
fn note_reported(owner: u64) {
    REPORTED
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .push(owner);
}

/// How many reports there are so far. A freed bridge's address can come back,
/// so a test only looks at reports made after its own mark.
#[cfg(test)]
pub(super) fn report_mark() -> usize {
    REPORTED
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .len()
}

#[cfg(test)]
pub(super) fn reported_since(mark: usize, owner: u64) -> bool {
    REPORTED
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)[mark..]
        .contains(&owner)
}
