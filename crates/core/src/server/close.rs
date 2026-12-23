//! One close per server, shared by everyone who asks for it.

use super::*;
use crate::error::{WtError, WtResult};
use crate::panic_guard;
use std::future::Future;
use std::sync::Mutex;
use tokio::sync::watch;

/// `None` while the drain runs.
type Outcome = watch::Receiver<Option<WtResult<()>>>;

/// The close in flight or done, once one was asked for.
#[derive(Default)]
pub(crate) struct ServerClose(Mutex<Option<Outcome>>);

fn failed(outcome: &Outcome) -> bool {
    match &*outcome.borrow() {
        Some(result) => result.is_err(),
        // Its drain is gone without an answer.
        None => outcome.has_changed().is_err(),
    }
}

impl Server {
    /// Closes the server. The first step is done when this returns: it stops
    /// accepting, closes every session with [`crate::SERVER_CLOSING_CLOSE_CODE`]
    /// and ends session events. The drain then runs whether or not the result
    /// is waited for.
    ///
    /// Every call shares one close and its result, except that a close which
    /// failed can be asked for again: its error names what was still in
    /// flight, and that may have ended since.
    pub fn close(self: &Arc<Self>) -> impl Future<Output = WtResult<()>> + Send + use<> {
        self.close_within(CloseDrainTiming::production())
    }

    pub(crate) fn close_within(
        self: &Arc<Self>,
        timing: CloseDrainTiming,
    ) -> impl Future<Output = WtResult<()>> + Send + use<> {
        let mut outcome = self.join_close(timing);
        async move {
            match outcome.wait_for(Option::is_some).await {
                Ok(result) => result.clone().unwrap_or(Ok(())),
                Err(_) => Err(WtError::exact("E_INTERNAL: server close ended unsettled")),
            }
        }
    }

    /// Whether a close was asked for, however it went.
    pub fn is_closing(&self) -> bool {
        self.close_slot().is_some()
    }

    fn close_slot(&self) -> std::sync::MutexGuard<'_, Option<Outcome>> {
        self.close.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn join_close(self: &Arc<Self>, timing: CloseDrainTiming) -> Outcome {
        let mut slot = self.close_slot();
        if let Some(outcome) = slot.as_ref().filter(|outcome| !failed(outcome)) {
            return outcome.clone();
        }
        let (settle, outcome) = watch::channel(None);
        *slot = Some(outcome.clone());
        let begun = panic_guard::catch_panic(|| {
            panic_guard::panic_point(self.id, "close");
            Ok(self.begin_close())
        });
        match begun {
            Ok(log) => {
                let server = Arc::clone(self);
                self.runtime.spawn(async move {
                    let drained = server.drain(log, timing).await;
                    settle.send_replace(Some(
                        drained.map_or(Ok(()), |reason| Err(WtError::exact(reason))),
                    ));
                });
            }
            Err(error) => {
                settle.send_replace(Some(Err(error)));
            }
        }
        outcome
    }
}

#[cfg(test)]
#[path = "close_tests.rs"]
mod tests;
