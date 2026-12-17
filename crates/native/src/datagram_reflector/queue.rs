//! Reflector sender queue and per-server rule registry.

use super::*;
use once_cell::sync::OnceCell;
use std::io;

/// One reflected send, already built by the read task: running it performs the
/// `send_datagram` and records the metrics.
pub type ReflectJob = Box<dyn FnOnce() + Send + 'static>;

/// Depth of the queue between the read tasks and the sender thread. Full means
/// the sender cannot keep up; the reply is dropped rather than queued forever.
const REFLECT_QUEUE_CAPACITY: usize = 65_536;

/// Why a reflected send could not be handed to the sender thread. Either way
/// the reply is dropped, never retried.
#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub enum ReflectQueueError {
    /// The sender thread is behind by a full queue.
    Full,
    /// No sender is available.
    Disconnected,
}

/// The producer half of the reflect sender queue.
pub(super) struct ReflectQueue {
    pub(super) tx: SyncSender<QueuedReflectJob>,
    pub(super) diagnostics: Option<Arc<crate::send_path_diagnostics::Component>>,
}

pub(super) struct QueuedReflectJob {
    job: ReflectJob,
    queue_wait: Option<crate::send_path_diagnostics::Interval>,
    reservation: Option<crate::send_path_diagnostics::Reservation>,
}

impl QueuedReflectJob {
    pub(super) fn run(mut self) {
        if let Some(interval) = self.queue_wait.take() {
            interval.finish();
        }
        // Counts attempts and queued ownership up to dequeue, not execution.
        drop(self.reservation.take());
        (self.job)();
    }

    fn rejected(mut self) {
        if let Some(interval) = self.queue_wait.take() {
            interval.reject();
        }
    }
}

impl ReflectQueue {
    /// The queue without its draining thread; the caller owns the receiver.
    pub(super) fn detached(capacity: usize) -> (Self, Receiver<QueuedReflectJob>) {
        let (tx, rx) = sync_channel(capacity);
        (
            Self {
                tx,
                diagnostics: crate::send_path_diagnostics::register("reflector"),
            },
            rx,
        )
    }

    pub(super) fn spawn(capacity: usize) -> io::Result<Self> {
        let (queue, rx) = Self::detached(capacity);
        std::thread::Builder::new()
            .name("wt-reflect-sender".to_string())
            .spawn(move || {
                for job in rx {
                    // One panicking reply must not silence every later one.
                    if std::panic::catch_unwind(AssertUnwindSafe(|| job.run())).is_err() {
                        static REPORTED: std::sync::Once = std::sync::Once::new();
                        REPORTED.call_once(|| {
                            crate::runtime_events::report_stderr!(
                                "webtransport-native: a reflected datagram send panicked; \
                                 the reply was dropped and the sender thread keeps draining"
                            );
                        });
                    }
                }
            })?;
        Ok(queue)
    }

    pub(super) fn enqueue(&self, job: ReflectJob) -> Result<(), ReflectQueueError> {
        use crate::send_path_diagnostics::{GaugeKind, IntervalKind};
        let job = QueuedReflectJob {
            job,
            queue_wait: self
                .diagnostics
                .as_ref()
                .and_then(|diag| diag.start(IntervalKind::ReflectQueueWait)),
            reservation: self
                .diagnostics
                .as_ref()
                .and_then(|diag| diag.reserve(GaugeKind::ReflectReservedSlots, 1)),
        };
        self.tx.try_send(job).map_err(|error| match error {
            TrySendError::Full(job) => {
                job.rejected();
                ReflectQueueError::Full
            }
            TrySendError::Disconnected(job) => {
                job.rejected();
                ReflectQueueError::Disconnected
            }
        })
    }
}

// Starting the sender when its first rule is installed lets setup report a
// thread-creation error before any datagram can match the rule. A later
// install retries transient startup failures.
static SENDER: OnceCell<ReflectQueue> = OnceCell::new();

pub(crate) fn send_call_interval() -> Option<crate::send_path_diagnostics::Interval> {
    SENDER
        .get()?
        .diagnostics
        .as_ref()
        .and_then(|diag| diag.start(crate::send_path_diagnostics::IntervalKind::ReflectSendCall))
}

/// Hand one reflected send to the sender thread. On `Err` the caller must drop
/// the reply.
pub fn enqueue(job: ReflectJob) -> Result<(), ReflectQueueError> {
    SENDER
        .get()
        .ok_or(ReflectQueueError::Disconnected)?
        .enqueue(job)
}

fn store() -> &'static RwLock<HashMap<u64, Arc<CompiledRule>>> {
    static STORE: OnceLock<RwLock<HashMap<u64, Arc<CompiledRule>>>> = OnceLock::new();
    STORE.get_or_init(|| RwLock::new(HashMap::new()))
}

/// Number of owners that currently have a rule. Read on the datagram hot path
/// so a process with no reflector installed pays one relaxed load instead of a
/// process-global `RwLock` read plus a `HashMap` lookup on every datagram.
static INSTALLED: AtomicUsize = AtomicUsize::new(0);

/// True when at least one server has a rule installed. Cheap enough to guard
/// the hot path with.
#[inline]
pub fn any_installed() -> bool {
    INSTALLED.load(Ordering::Relaxed) > 0
}

pub fn set_rule(owner_server_id: u64, rule: Option<Arc<CompiledRule>>) -> io::Result<()> {
    match rule {
        Some(rule) => install_rule(owner_server_id, rule, || {
            SENDER
                .get_or_try_init(|| ReflectQueue::spawn(REFLECT_QUEUE_CAPACITY))
                .map(|_| ())
        }),
        None => {
            clear_owner(owner_server_id);
            Ok(())
        }
    }
}

pub(super) fn install_rule(
    owner_server_id: u64,
    rule: Arc<CompiledRule>,
    start_sender: impl FnOnce() -> io::Result<()>,
) -> io::Result<()> {
    start_sender()?;
    let _ = monotonic_ns();
    let mut map = store()
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if map.insert(owner_server_id, rule).is_none() {
        INSTALLED.fetch_add(1, Ordering::Relaxed);
    }
    Ok(())
}

pub fn rule_for(owner_server_id: u64) -> Option<Arc<CompiledRule>> {
    let map = store()
        .read()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    map.get(&owner_server_id).cloned()
}

pub fn clear_owner(owner_server_id: u64) {
    let mut map = store()
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if map.remove(&owner_server_id).is_some() {
        INSTALLED.fetch_sub(1, Ordering::Relaxed);
    }
}
