//! A deadline on how long a closed server's endpoint driver may live.
//!
//! quinn keeps the endpoint driver, and with it the UDP socket, until every
//! connection has finished closing: three probe timeouts for each whose peer has
//! not confirmed the close (at most 1 s for one that has), which on a slow or
//! overloaded path outlasts `close()` by far. A close therefore arms this
//! cut, and the quinn runtime wrappers drop the driver once it is due. quinn
//! then ends every connection driver, which releases the socket unless
//! something still holds a clone of a connection.
//!
//! Dropping the driver also ends every close not sent yet, so the cut is armed
//! for a while after the sessions close, never for at once.

use std::future::Future;
use std::pin::Pin;
use tokio::sync::watch;
use tokio::time::Instant;

pub(crate) type Task = Pin<Box<dyn Future<Output = ()> + Send>>;

pub(crate) struct EndpointCut(watch::Sender<Option<Instant>>);

impl Default for EndpointCut {
    fn default() -> Self {
        Self(watch::Sender::new(None))
    }
}

impl EndpointCut {
    /// Ends the driver at `deadline`, unless an earlier one is armed.
    pub(crate) fn arm(&self, deadline: Instant) {
        self.0.send_if_modified(|armed| {
            let earlier = armed.is_none_or(|current| deadline < current);
            if earlier {
                *armed = Some(deadline);
            }
            earlier
        });
    }

    /// `driver`, dropped once an armed deadline passes. The timer runs with
    /// the driver, on its runtime, so it needs nothing of whoever armed it.
    pub(crate) fn bound(&self, driver: Task) -> Task {
        let armed = self.0.subscribe();
        Box::pin(async move {
            tokio::select! {
                biased;
                () = due(armed) => {}
                () = driver => {}
            }
        })
    }
}

/// Resolves at the armed deadline. Never armed, it never resolves, even when
/// the arming side is gone.
async fn due(mut armed: watch::Receiver<Option<Instant>>) {
    loop {
        let deadline = *armed.borrow_and_update();
        let expiry = async {
            match deadline {
                Some(at) => tokio::time::sleep_until(at).await,
                None => std::future::pending().await,
            }
        };
        tokio::pin!(expiry);
        tokio::select! {
            biased;
            () = &mut expiry => return,
            rearmed = armed.changed() => {
                if rearmed.is_err() {
                    return expiry.await;
                }
            }
        }
    }
}

#[cfg(test)]
#[path = "endpoint_cut_tests.rs"]
mod tests;
