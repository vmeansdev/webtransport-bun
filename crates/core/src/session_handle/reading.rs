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

/// What the last read of a stream left for the next.
#[derive(Default)]
struct Left {
    /// The read itself, if its caller dropped it, with the transport stream
    /// and any bytes it holds.
    read: Option<(Read, Handle)>,
    /// What arrived beyond the caller's limit.
    rest: Option<CoalescedChunks>,
}

#[derive(Clone, Default)]
pub(super) struct Reading(Arc<Mutex<Left>>);

impl Reading {
    /// Goes on with what was left behind, or begins a read. It gives at most
    /// `limit` bytes.
    pub(super) async fn resume(self, limit: usize, begin: impl FnOnce() -> Read) -> Outcome {
        let mut left = self.0.lock().await;
        let got = match left.rest.take() {
            Some(rest) => Ok(Some(rest)),
            None => {
                let begun = || (begin(), Handle::current());
                let (read, _) = left.read.get_or_insert_with(begun);
                let outcome = read.as_mut().await;
                left.read = None;
                outcome
            }
        };
        got.map(|some| {
            some.map(|mut chunks| {
                left.rest = chunks.split_off(limit);
                chunks
            })
        })
    }

    /// Whether a read is running or left something for the next.
    pub(super) fn is_begun(&self) -> bool {
        self.0
            .try_lock()
            .map_or(true, |left| left.read.is_some() || left.rest.is_some())
    }

    /// Lets a read that was left behind see that its stream was stopped, and
    /// tell the peer. One that is being waited for sees it by itself.
    pub(super) fn stopped(&self) {
        let Ok(mut left) = self.0.try_lock() else {
            return;
        };
        left.rest = None;
        if let Some((read, runtime)) = left.read.as_mut() {
            let _in = runtime.enter();
            let mut context = Context::from_waker(Waker::noop());
            if read.as_mut().poll(&mut context).is_ready() {
                left.read = None;
            }
        }
    }
}
