//! Whether the UDP socket a server endpoint wrapped is closed yet.
//!
//! quinn closes the socket only when its endpoint driver and every connection
//! have let go of it, which can be after every task this server tracks has
//! finished. The quinn runtime wrappers record a `Weak` to what holds the
//! descriptor, so a server close can wait, bounded, until a rebind of the same
//! port succeeds.

use std::sync::{Arc, Mutex, Weak};
use wtransport::quinn::AsyncUdpSocket;

enum Held {
    Socket(Weak<dyn AsyncUdpSocket>),
    Token(Weak<()>),
}

#[derive(Default)]
pub struct SocketWitness(Mutex<Vec<Held>>);

impl SocketWitness {
    /// Records the socket the runtime wrapped; it closes when this drops.
    pub(crate) fn record_socket(&self, socket: &Arc<dyn AsyncUdpSocket>) {
        self.held().push(Held::Socket(Arc::downgrade(socket)));
    }

    /// Records a token whose last strong reference drops only after the
    /// descriptors held next to it.
    pub fn record_token(&self, token: &Arc<()>) {
        self.held().push(Held::Token(Arc::downgrade(token)));
    }

    /// True once everything recorded was let go of; also before anything was
    /// bound. A socket's descriptor closes an instant after that.
    pub(crate) fn released(&self) -> bool {
        self.held().iter().all(|held| match held {
            Held::Socket(weak) => weak.strong_count() == 0,
            Held::Token(weak) => weak.strong_count() == 0,
        })
    }

    pub(crate) fn was_bound(&self) -> bool {
        !self.held().is_empty()
    }

    // Weak handles stay valid whatever a panicking holder left half done.
    fn held(&self) -> std::sync::MutexGuard<'_, Vec<Held>> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn released_only_once_every_recorded_holder_is_gone() {
        let witness = SocketWitness::default();
        assert!(witness.released(), "nothing bound, nothing to wait for");
        let a = Arc::new(());
        let b = Arc::new(());
        witness.record_token(&a);
        witness.record_token(&b);
        assert!(!witness.released());
        drop(a);
        assert!(!witness.released(), "one holder left");
        drop(b);
        assert!(witness.released());
    }
}
