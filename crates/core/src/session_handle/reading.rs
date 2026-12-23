//! Reads of a stream that may be dropped at any point.

use crate::client_stream::CoalescedChunks;
use crate::error::WtResult;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Waker};
use tokio::runtime::Handle;
use tokio::sync::Mutex;

type Outcome = WtResult<Option<CoalescedChunks>>;
type Read = Pin<Box<dyn Future<Output = Outcome> + Send>>;

/// A stream's read in progress. A caller that drops its read leaves it here,
/// with the transport stream and any bytes it holds, for the next to go on
/// with.
#[derive(Clone, Default)]
pub(super) struct Reading(Arc<Mutex<Option<(Read, Handle)>>>);

impl Reading {
    /// Goes on with the read that was left behind, or begins one.
    pub(super) async fn resume(self, begin: impl FnOnce() -> Read) -> Outcome {
        let mut left = self.0.lock().await;
        let (read, _) = left.get_or_insert_with(|| (begin(), Handle::current()));
        let outcome = read.as_mut().await;
        *left = None;
        outcome
    }

    /// Lets a read that was left behind see that its stream was stopped, and
    /// tell the peer. One that is being waited for sees it by itself.
    pub(super) fn stopped(&self) {
        let Ok(mut left) = self.0.try_lock() else {
            return;
        };
        if let Some((read, runtime)) = left.as_mut() {
            let _in = runtime.enter();
            let mut context = Context::from_waker(Waker::noop());
            if read.as_mut().poll(&mut context).is_ready() {
                *left = None;
            }
        }
    }
}
