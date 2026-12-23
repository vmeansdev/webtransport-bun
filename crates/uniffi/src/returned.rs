//! What a cancelled operation had already received, for the next one.

use parking_lot::Mutex;
use std::collections::VecDeque;
use std::future::Future;
use tokio::sync::Notify;

pub(crate) struct Returned<T> {
    items: Mutex<VecDeque<T>>,
    some: Notify,
}

impl<T> Default for Returned<T> {
    fn default() -> Self {
        Self {
            items: Mutex::default(),
            some: Notify::new(),
        }
    }
}

impl<T> Returned<T> {
    pub(crate) fn give(&self, item: T) {
        self.items.lock().push_front(item);
        self.some.notify_one();
    }

    pub(crate) fn take(&self) -> Option<T> {
        self.items.lock().pop_front()
    }

    /// One that was given back, also while this waits, or else what `next`
    /// gives. `next` loses nothing when it is dropped.
    pub(crate) async fn or<F: Future<Output = Option<T>>>(&self, next: F) -> Option<T> {
        let mut next = std::pin::pin!(next);
        loop {
            // Before looking, so that one given back in between wakes this.
            let some = self.some.notified();
            if let Some(item) = self.take() {
                return Some(item);
            }
            tokio::select! {
                biased;
                () = some => {}
                item = &mut next => return item,
            }
        }
    }
}
