use super::*;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

#[derive(Default)]
struct Counts {
    aborted: AtomicUsize,
    dropped: AtomicUsize,
}

struct Fake(Arc<Counts>);

impl Abort for Fake {
    fn abort(self) {
        self.0.aborted.fetch_add(1, Ordering::SeqCst);
        // Aborted, not released: an abort leaves nothing to drop.
        let _aborted = std::mem::ManuallyDrop::new(self);
    }
}

impl Drop for Fake {
    fn drop(&mut self) {
        self.0.dropped.fetch_add(1, Ordering::SeqCst);
    }
}

fn slot() -> (TsfnSlot<Fake>, Arc<Counts>) {
    let counts = Arc::new(Counts::default());
    (TsfnSlot::new(Fake(Arc::clone(&counts))), counts)
}

/// The environment's teardown aborts the function on its own thread, once, and
/// nothing reaches it afterwards: not a call, not the owner's release.
#[test]
fn an_abandoned_function_is_aborted_once_and_never_called_or_released() {
    let (slot, counts) = slot();
    assert_eq!(slot.with(|_| 7), Some(7), "callable until abandoned");
    slot.take_back();
    assert_eq!(counts.aborted.load(Ordering::SeqCst), 1, "aborted");
    assert_eq!(slot.with(|_| 7), None, "no call after the teardown");
    slot.take_back();
    slot.release();
    drop(slot);
    assert_eq!(counts.aborted.load(Ordering::SeqCst), 1, "aborted once");
    assert_eq!(
        counts.dropped.load(Ordering::SeqCst),
        0,
        "the owner never releases it afterwards"
    );
}

/// An owner done with it releases it where it is, unaborted, and a later
/// teardown finds nothing to take.
#[test]
fn a_released_function_is_dropped_and_not_aborted_at_teardown() {
    let (slot, counts) = slot();
    slot.release();
    assert_eq!(counts.dropped.load(Ordering::SeqCst), 1, "released");
    assert_eq!(slot.with(|_| ()), None);
    slot.take_back();
    assert_eq!(counts.aborted.load(Ordering::SeqCst), 0, "nothing to abort");
}
