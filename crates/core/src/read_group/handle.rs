//! The group as its consumer holds it.

use super::*;
use std::future::Future;

/// A receive queue shared by many streams (see the module's documentation).
/// Dropping it leaves its feeders to end by themselves.
pub struct ReadGroup {
    shared: Arc<GroupShared>,
    id: u32,
}

impl Default for ReadGroup {
    fn default() -> Self {
        Self::new()
    }
}

impl ReadGroup {
    pub fn new() -> Self {
        let shared = Arc::new(GroupShared::new());
        let id = NEXT_GROUP_ID.fetch_add(1, Ordering::Relaxed);
        if let Ok(mut groups) = GROUPS.lock() {
            groups.retain(|_, weak| weak.strong_count() > 0);
            groups.insert(id, Arc::downgrade(&shared));
        }
        Self { shared, id }
    }

    /// Creates stream `key`'s credit (`credit` bytes, positive) before its
    /// feeder starts. Fails if the key is still live; a prepared key that is
    /// cancelled before its feeder starts is forgotten, and that feeder then
    /// ends without reading.
    pub fn prepare(&self, key: u32, credit: u32) -> std::result::Result<(), &'static str> {
        self.shared.prepare(key, i64::from(credit))
    }

    /// Keys prepared or feeding.
    pub fn live_keys(&self) -> usize {
        self.shared.live_keys()
    }

    /// The id a stream's feeder names this group by.
    pub fn id(&self) -> u32 {
        self.id
    }

    /// Resolves once an entry is queued or [`Self::wake`] was called; None
    /// once the group is closed. The wait owns the group's shared state,
    /// never the handle.
    pub fn wait_next(
        &self,
        max_entries: usize,
    ) -> impl Future<Output = Option<ReadyBatch>> + Send + use<> {
        next_batch(Arc::clone(&self.shared), max_entries)
    }

    /// Returns `bytes` of credit to stream `key`'s feeder. A key with no live
    /// feeder is ignored: the stream already ended.
    pub fn grant(&self, key: u32, bytes: u32) {
        if let Some(credit) = self.shared.credit(key) {
            credit
                .available
                .fetch_add(i64::from(bytes), Ordering::AcqRel);
            credit.notify.notify_one();
        }
    }

    /// Stops stream `key`'s feeder at its next credit check and drops what it
    /// already queued. What a read still in flight returns is dropped too, so
    /// a cancelled key never leaves anything in the queue
    /// (`GroupShared::cancel`, `push_fed`). A prepared key whose feeder has
    /// not started is forgotten, and that feeder ends before it reads.
    pub fn cancel(&self, key: u32) {
        self.shared.cancel(key);
    }

    /// Resolves the pending wait even if nothing is queued.
    pub fn wake(&self) {
        if let Ok(mut queue) = self.shared.queue.lock() {
            queue.woken = true;
        }
        self.shared.ready.notify_one();
    }

    /// Ends every wait with None, stops the feeders at their next credit
    /// check and drops what is queued.
    pub fn close(&self) {
        self.shared.close();
    }

    /// Data entries the feeders produced since the group was made.
    pub fn data_entries(&self) -> u64 {
        self.shared.data_entries.load(Ordering::Relaxed)
    }

    /// Those of [`Self::data_entries`] a batched read produced.
    pub fn batched_entries(&self) -> u64 {
        self.shared.batched_entries.load(Ordering::Relaxed)
    }

    /// Payload bytes queued and not yet taken.
    pub fn queued_bytes(&self) -> usize {
        self.shared.queued_bytes()
    }

    /// Entries queued and not yet taken.
    pub fn queued(&self) -> usize {
        self.shared.queued()
    }
}

async fn next_batch(shared: Arc<GroupShared>, max_entries: usize) -> Option<ReadyBatch> {
    loop {
        if shared.is_closed() {
            return None;
        }
        if shared.has_ready() {
            return Some(ReadyBatch {
                shared,
                max_entries,
            });
        }
        shared.ready.notified().await;
    }
}

/// The result of one wait. It takes from the queue as it is iterated, so it
/// carries everything queued by then rather than what was queued at wake.
pub struct ReadyBatch {
    shared: Arc<GroupShared>,
    max_entries: usize,
}

impl IntoIterator for ReadyBatch {
    type Item = GroupEntry;
    type IntoIter = TakenEntries;

    fn into_iter(self) -> TakenEntries {
        if let Ok(mut queue) = self.shared.queue.lock() {
            queue.woken = false;
        }
        TakenEntries {
            batch: self,
            taken: CrossingTally::default(),
        }
    }
}

/// Takes entries off the queue **one at a time**: a caller that drops each
/// payload once it is copied holds at most one entry twice. It also stops at
/// `GROUP_CROSSING_MAX_BYTES`; what is left stays queued, under its
/// reservations, for the next wait.
pub struct TakenEntries {
    batch: ReadyBatch,
    taken: CrossingTally,
}

impl Iterator for TakenEntries {
    type Item = GroupEntry;

    fn next(&mut self) -> Option<GroupEntry> {
        let ReadyBatch {
            shared,
            max_entries,
        } = &self.batch;
        shared.take_for_crossing(&mut self.taken, *max_entries, GROUP_CROSSING_MAX_BYTES)
    }
}
