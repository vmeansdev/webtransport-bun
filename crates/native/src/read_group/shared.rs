//! GroupShared queue, credit accounting, and feeder loop.

use super::*;

impl GroupShared {
    pub(super) fn new() -> Self {
        Self {
            queue: Mutex::new(GroupQueue::default()),
            ready: Notify::new(),
            closed: AtomicBool::new(false),
            credits: Mutex::new(Credits::default()),
            batched_entries: AtomicU64::new(0),
            data_entries: AtomicU64::new(0),
        }
    }

    pub(super) fn is_closed(&self) -> bool {
        self.closed.load(Ordering::Acquire)
    }

    /// Queue one entry and wake `next` (tests; feeders use `push_fed`). A
    /// closed group drops the entry, which releases its reservations.
    #[cfg(test)]
    pub(super) fn push(&self, key: u32, payload: GroupPayload) {
        if self.is_closed() {
            return;
        }
        if let Ok(mut queue) = self.queue.lock() {
            queue.entries.push_back(GroupEntry { key, payload });
        }
        // `notify_one` stores a permit when `next` is not parked yet, so a
        // push between `next`'s empty check and its await is never lost.
        self.ready.notify_one();
    }

    /// Queue a feeder's entry unless its key was cancelled (or the group
    /// closed). The check runs under the queue lock, which `cancel` also
    /// holds while it marks the key and purges its queued entries, so a read
    /// that completes after a cancel can never leave an entry behind that no
    /// `next()` would drain: it is dropped here, releasing its reservations.
    pub(super) fn push_fed(&self, key: u32, credit: &Credit, payload: GroupPayload) {
        let rejected = match self.queue.lock() {
            Ok(mut queue) => {
                if self.is_closed() || credit.cancelled.load(Ordering::Acquire) {
                    Some(payload)
                } else {
                    queue.entries.push_back(GroupEntry { key, payload });
                    None
                }
            }
            Err(_) => Some(payload),
        };
        if rejected.is_none() {
            self.ready.notify_one();
        }
        // Dropped outside the lock: a batch's drop releases its budget.
        drop(rejected);
    }

    /// Create `key`'s credit before its feeder starts. Fails if the key is
    /// still live (prepared or feeding) or the credit is not positive.
    pub(super) fn prepare(&self, key: u32, initial: i64) -> std::result::Result<(), &'static str> {
        if initial <= 0 {
            return Err("E_INVALID_ARGUMENT: read group credit must be positive");
        }
        let Ok(mut credits) = self.credits.lock() else {
            return Err("E_INTERNAL: read group lock poisoned");
        };
        if credits.live.contains_key(&key) {
            return Err("E_INVALID_ARGUMENT: read group key already live");
        }
        credits.live.insert(key, Arc::new(Credit::new(initial)));
        Ok(())
    }

    /// The feeder takes its prepared credit.
    pub(super) fn claim(&self, key: u32) -> Registration {
        let Ok(credits) = self.credits.lock() else {
            return Registration::NotPrepared;
        };
        match credits.live.get(&key) {
            None => Registration::NotPrepared,
            Some(credit) => {
                if credit.claimed.swap(true, Ordering::AcqRel) {
                    Registration::Duplicate
                } else {
                    Registration::Fed(credit.clone())
                }
            }
        }
    }

    pub(super) fn unregister(&self, key: u32, credit: &Arc<Credit>) {
        if let Ok(mut credits) = self.credits.lock() {
            if credits
                .live
                .get(&key)
                .is_some_and(|c| Arc::ptr_eq(c, credit))
            {
                credits.live.remove(&key);
            }
        }
    }

    pub(super) fn credit(&self, key: u32) -> Option<Arc<Credit>> {
        self.credits.lock().ok()?.live.get(&key).cloned()
    }

    /// Stop `key`'s feeder at its next credit check. A prepared key whose
    /// feeder has not claimed it yet is removed, so that feeder finds nothing
    /// and ends before it reads. A key that is not live — its feeder already
    /// ended — needs nothing, and nothing is kept for it.
    pub(super) fn cancel(&self, key: u32) {
        let Ok(mut credits) = self.credits.lock() else {
            return;
        };
        let Some(credit) = credits.live.get(&key).cloned() else {
            return;
        };
        // Mark and purge under the queue lock (see `push_fed`): entries the
        // key already queued are dropped now, and later ones never land.
        let purged: Vec<GroupEntry> = match self.queue.lock() {
            Ok(mut queue) => {
                credit.cancelled.store(true, Ordering::Release);
                let (purged, kept): (Vec<GroupEntry>, Vec<GroupEntry>) =
                    queue.entries.drain(..).partition(|e| e.key == key);
                queue.entries.extend(kept);
                purged
            }
            Err(_) => {
                credit.cancelled.store(true, Ordering::Release);
                Vec::new()
            }
        };
        if credit.claimed.load(Ordering::Acquire) {
            credit.notify.notify_one();
        } else {
            credits.live.remove(&key);
        }
        drop(credits);
        drop(purged);
    }

    /// Payload bytes queued and not yet drained (diagnostics and tests).
    pub(super) fn queued_bytes(&self) -> usize {
        self.queue
            .lock()
            .map(|q| {
                q.entries
                    .iter()
                    .map(|e| match &e.payload {
                        GroupPayload::Data(chunk) => chunk.len(),
                        GroupPayload::End | GroupPayload::Error(_) => 0,
                    })
                    .sum()
            })
            .unwrap_or(0)
    }

    /// Live keys (prepared or feeding): diagnostics and tests.
    pub(super) fn live_keys(&self) -> usize {
        self.credits.lock().map(|c| c.live.len()).unwrap_or(0)
    }

    /// Take the next entry for a crossing, or None once it is full: at most
    /// `max_entries`, and no data entry that would take the crossing past
    /// `max_bytes` unless it is the first (terminal entries cost nothing). One entry per lock, so the caller
    /// converts and drops each before the next is taken.
    pub(super) fn take_for_crossing(
        &self,
        taken: &mut CrossingTally,
        max_entries: usize,
        max_bytes: usize,
    ) -> Option<GroupEntry> {
        if taken.entries >= max_entries.max(1) {
            return None;
        }
        let mut queue = self.queue.lock().ok()?;
        let len = match &queue.entries.front()?.payload {
            GroupPayload::Data(chunk) => chunk.len(),
            GroupPayload::End | GroupPayload::Error(_) => 0,
        };
        if taken.entries > 0 && len > 0 && taken.bytes + len > max_bytes {
            return None;
        }
        let entry = queue.entries.pop_front()?;
        taken.entries += 1;
        taken.bytes += len;
        Some(entry)
    }

    #[cfg(test)]
    pub(super) fn queued(&self) -> usize {
        self.queue.lock().map(|q| q.entries.len()).unwrap_or(0)
    }

    pub(super) fn has_ready(&self) -> bool {
        self.queue
            .lock()
            .map(|q| !q.entries.is_empty() || q.woken)
            .unwrap_or(true)
    }

    pub(super) fn close(&self) {
        self.closed.store(true, Ordering::Release);
        if let Ok(mut queue) = self.queue.lock() {
            queue.entries.clear();
        }
        self.ready.notify_one();
        if let Ok(credits) = self.credits.lock() {
            for credit in credits.live.values() {
                credit.notify.notify_one();
            }
        }
    }
}

/// Payload bytes one `next()` crossing may carry. A crossing always takes
/// its first entry, then stops before an entry that would exceed this, so
/// one crossing never materializes more than this in JavaScript (or one
/// entry, if a single batch is larger) on top of what is still queued.
pub(crate) const GROUP_CROSSING_MAX_BYTES: usize = 1024 * 1024;

/// What a crossing has taken so far.
#[derive(Default)]
pub(crate) struct CrossingTally {
    pub(super) entries: usize,
    pub(super) bytes: usize,
}

pub(super) static NEXT_GROUP_ID: AtomicU32 = AtomicU32::new(1);
pub(super) static GROUPS: Lazy<Mutex<HashMap<u32, Weak<GroupShared>>>> =
    Lazy::new(|| Mutex::new(HashMap::new()));

pub(crate) fn lookup_group(id: u32) -> Option<Arc<GroupShared>> {
    GROUPS.lock().ok()?.get(&id)?.upgrade()
}

/// The feeder loop both receive handles run: read under credit, push what
/// came back, stop at the stream's terminal event, a cancel, or group close.
///
/// `read` is the handle's own read (`read_batch_inner` or `read_inner`), so a
/// feeder delivers exactly what the direct readable would, in the same order,
/// with the same terminal events.
pub(crate) async fn run_feeder<F, Fut>(
    group: Arc<GroupShared>,
    key: u32,
    mut read: F,
) -> Option<String>
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = Result<Option<FeedChunk>>>,
{
    let credit = match group.claim(key) {
        Registration::Fed(credit) => credit,
        // Cancelled before the feeder started: end unread.
        Registration::NotPrepared => return None,
        Registration::Duplicate => {
            return Some("E_INVALID_ARGUMENT: read group key already fed".to_string())
        }
    };
    loop {
        // Park until JavaScript grants credit, the stream is cancelled, or
        // the group closes. `notify_one` permits make a grant that lands
        // between the check and the await wake this wait.
        loop {
            if group.is_closed() || credit.cancelled.load(Ordering::Acquire) {
                group.unregister(key, &credit);
                return None;
            }
            if credit.available.load(Ordering::Acquire) > 0 {
                break;
            }
            credit.notify.notified().await;
        }
        match read().await {
            Ok(Some(chunk)) => {
                credit
                    .available
                    .fetch_sub(chunk.len() as i64, Ordering::AcqRel);
                group.data_entries.fetch_add(1, Ordering::Relaxed);
                if matches!(chunk, FeedChunk::Batch(_)) {
                    group.batched_entries.fetch_add(1, Ordering::Relaxed);
                }
                group.push_fed(key, &credit, GroupPayload::Data(chunk));
            }
            Ok(None) => {
                group.push_fed(key, &credit, GroupPayload::End);
                break;
            }
            Err(error) => {
                group.push_fed(key, &credit, GroupPayload::Error(error.reason.clone()));
                break;
            }
        }
    }
    group.unregister(key, &credit);
    None
}
