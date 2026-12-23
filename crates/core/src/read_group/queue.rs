//! The group's queue of fed entries, with a count of them per key.

use super::GroupEntry;
use std::collections::{HashMap, VecDeque};

#[derive(Default)]
pub(super) struct GroupQueue {
    entries: VecDeque<GroupEntry>,
    /// Entries queued per key, kept with `entries`, so a cancel only scans
    /// the queue when its key has something in it. Keys at zero are removed.
    per_key: HashMap<u32, usize>,
    /// Set by `wake`: the pending `next` resolves even with nothing queued,
    /// so the JS pump can observe that it has no streams left and stop.
    pub(super) woken: bool,
}

impl GroupQueue {
    pub(super) fn push_back(&mut self, entry: GroupEntry) {
        *self.per_key.entry(entry.key).or_default() += 1;
        self.entries.push_back(entry);
    }

    pub(super) fn front(&self) -> Option<&GroupEntry> {
        self.entries.front()
    }

    pub(super) fn pop_front(&mut self) -> Option<GroupEntry> {
        let entry = self.entries.pop_front()?;
        if let std::collections::hash_map::Entry::Occupied(mut count) =
            self.per_key.entry(entry.key)
        {
            *count.get_mut() -= 1;
            if *count.get() == 0 {
                count.remove();
            }
        }
        Some(entry)
    }

    /// Take every entry `key` has queued, keeping the others in order.
    ///
    /// Exception (P1): cancelling N keys one by one scans the queue N times.
    /// Each key's entries are bounded by its credit, a whole-group teardown
    /// uses `clear()` (O(Q)), and purged entries must come back at once to
    /// release their reservations, which rules out tombstones. Expires if a
    /// benchmark of single-stream cancels at the group's maximum stream count
    /// shows teardown above budget.
    pub(super) fn purge(&mut self, key: u32) -> Vec<GroupEntry> {
        let Some(count) = self.per_key.remove(&key) else {
            return Vec::new();
        };
        let mut purged = Vec::with_capacity(count);
        // One turn of the queue in place: the key's entries leave, every
        // other entry goes back to the end, so their order is kept without
        // a second queue.
        for _ in 0..self.entries.len() {
            let Some(entry) = self.entries.pop_front() else {
                break;
            };
            if entry.key == key {
                purged.push(entry);
            } else {
                self.entries.push_back(entry);
            }
        }
        purged
    }

    pub(super) fn len(&self) -> usize {
        self.entries.len()
    }

    /// Every queued entry, oldest first.
    pub(super) fn iter(&self) -> impl Iterator<Item = &GroupEntry> {
        self.entries.iter()
    }

    pub(super) fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub(super) fn clear(&mut self) {
        self.entries.clear();
        self.per_key.clear();
    }

    #[cfg(test)]
    pub(super) fn counts(&self) -> HashMap<u32, usize> {
        self.per_key.clone()
    }
}
