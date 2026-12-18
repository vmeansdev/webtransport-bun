use super::{pacer, record_report, Job, Worker};
use crate::session::SendRefusal::WouldBlock;

/// Moves the worker `Running -> Recovering -> Stopped` if the pacer thread
/// leaves any way other than the idle exit — a panic in a send, or a poisoned
/// lock.
///
/// Without it the worker stays `Running` for a thread that is gone, no
/// submission ever respawns one, and the queue wedges permanently with every
/// subsequent target refused. The idle exit stops the worker itself, under the
/// lock and in the same critical section that observed the queue empty, and
/// sets `clean` so this guard leaves it alone: stopping it a second time from
/// outside that section is what would let a second pacer thread start while the
/// first still holds a schedule, and two cursors is two paces.
#[derive(Default)]
pub(super) struct ExitGuard {
    pub(super) clean: bool,
    pub(super) active: Option<Job>,
    pub(super) completed: usize,
}

impl Drop for ExitGuard {
    fn drop(&mut self) {
        if self.clean {
            return;
        }
        // A poisoned queue is exactly the case this exists for, so the poison is
        // stepped over rather than propagated.
        let mut queue = match pacer().queue.lock() {
            Ok(queue) => queue,
            Err(poisoned) => poisoned.into_inner(),
        };
        // Keep the charges until the abandoned buffers are gone. Submissions
        // during reporting must neither join the dead worker nor double the
        // byte budget. Never hold the submission lock while reporting.
        queue.worker = Worker::Recovering;
        let waiting = std::mem::take(&mut queue.jobs);
        drop(queue);
        if let Some(job) = self.active.take() {
            for id in job.targets.iter().skip(self.completed) {
                record_report(job.owner_server_id, id, WouldBlock);
            }
        }
        for job in waiting {
            for id in &job.targets {
                record_report(job.owner_server_id, id, WouldBlock);
            }
        }
        let mut queue = pacer().queue.lock().unwrap_or_else(|e| e.into_inner());
        queue.pending_targets = 0;
        queue.pending_bytes = 0;
        queue.worker = Worker::Stopped;
    }
}
