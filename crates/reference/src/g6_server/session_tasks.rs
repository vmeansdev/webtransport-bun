use std::future::Future;
use std::time::Duration;
use tokio::task::{JoinError, JoinHandle, JoinSet};
use tokio::time::Instant;

/// How the per-connection tasks ended, as reported in the summary.
#[derive(Default, Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct SessionTaskReport {
    pub(super) joined: u64,
    pub(super) panicked: u64,
    /// Still running at the shutdown deadline, so aborted.
    pub(super) aborted: u64,
}

/// Owns every per-connection task the acceptor spawns, so none outlives the
/// run and a panic in one reaches the summary instead of vanishing.
pub(super) struct SessionTasks {
    set: JoinSet<()>,
    report: SessionTaskReport,
}

impl SessionTasks {
    pub(super) fn new() -> Self {
        Self {
            set: JoinSet::new(),
            report: SessionTaskReport::default(),
        }
    }

    /// Reaps finished tasks first, so a long run with reconnects keeps only
    /// live sessions in the set.
    pub(super) fn spawn<F>(&mut self, task: F)
    where
        F: Future<Output = ()> + Send + 'static,
    {
        while let Some(result) = self.set.try_join_next() {
            self.record(result);
        }
        self.set.spawn(task);
    }

    #[cfg(test)]
    pub(super) fn len(&self) -> usize {
        self.set.len()
    }

    fn record(&mut self, result: Result<(), JoinError>) {
        match result {
            Ok(()) => self.report.joined += 1,
            Err(error) if error.is_panic() => self.report.panicked += 1,
            Err(_) => self.report.aborted += 1,
        }
    }

    /// Joins the remaining tasks until `deadline`, then aborts the rest and
    /// waits for the aborts to land, so shutdown stays bounded.
    pub(super) async fn join_until(mut self, deadline: Instant) -> SessionTaskReport {
        loop {
            match tokio::time::timeout_at(deadline, self.set.join_next()).await {
                Ok(Some(result)) => self.record(result),
                Ok(None) => break,
                Err(_) => {
                    self.set.abort_all();
                    while let Some(result) = self.set.join_next().await {
                        self.record(result);
                    }
                    break;
                }
            }
        }
        self.report
    }
}

/// Waits for the acceptor to stop, so every connection it let in is there to
/// close, runs `close`, and then joins the session tasks within `grace` from
/// the close. Shutdown takes at least `grace`, as the close grace always did.
pub(super) async fn close_and_join(
    acceptor: JoinHandle<SessionTasks>,
    close: impl FnOnce(),
    grace: Duration,
) -> Result<SessionTaskReport, JoinError> {
    let sessions = acceptor.await?;
    close();
    let deadline = Instant::now() + grace;
    let report = sessions.join_until(deadline).await;
    tokio::time::sleep_until(deadline).await;
    Ok(report)
}

/// Joins a session's helper tasks and re-raises the first panic, so the
/// session task itself is reported as panicked.
pub(super) async fn join_helpers(mut helpers: JoinSet<()>) {
    while let Some(result) = helpers.join_next().await {
        if let Err(error) = result
            && error.is_panic()
        {
            std::panic::resume_unwind(error.into_panic());
        }
    }
}
