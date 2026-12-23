use super::Counters;
use std::sync::atomic::Ordering;
use std::time::Instant;

pub(super) fn within_budget(counters: &Counters) -> bool {
    counters.workload_deadlines.load(Ordering::Relaxed) == 0
}

pub(super) async fn connect<T>(
    cutoff: Instant,
    counters: &Counters,
    attempt: impl std::future::Future<Output = T>,
) -> Option<T> {
    if Instant::now() < cutoff {
        tokio::select! {
            biased;
            _ = tokio::time::sleep_until(cutoff.into()) => {}
            outcome = attempt => return Some(outcome),
        }
    }
    counters.workload_deadlines.fetch_add(1, Ordering::Relaxed);
    counters.sessions_err.fetch_add(1, Ordering::Relaxed);
    eprintln!("load-client: connection workload deadline elapsed");
    None
}

fn expired(counters: &Counters) -> Failure {
    counters.workload_deadlines.fetch_add(1, Ordering::Relaxed);
    "stream workload deadline elapsed".into()
}

type Failure = Box<dyn std::error::Error + Send + Sync>;

/// A single run-wide cutoff includes opening, writing and waiting for peer ACK.
/// No stage (or later stream) receives a fresh timeout.
pub(super) async fn complete(
    cutoff: Instant,
    counters: &Counters,
    closed: impl std::future::Future<Output = impl std::fmt::Display>,
    operation: impl std::future::Future<Output = Result<(), Failure>>,
) -> Result<(), Failure> {
    if Instant::now() >= cutoff {
        return Err(expired(counters));
    }
    tokio::select! {
        biased;
        _ = tokio::time::sleep_until(cutoff.into()) => Err(expired(counters)),
        reason = closed => Err(format!("connection closed before stream completion: {reason}").into()),
        result = operation => result,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::future::{pending, ready};
    use std::time::Duration;

    #[tokio::test]
    async fn connect_preserves_refusal_and_cancels_stalled_work_without_budget_credit() {
        let c = Counters::default();
        let limit = Instant::now() + Duration::from_secs(2);
        assert_eq!(
            connect(limit, &c, ready(Ok::<_, &str>(42))).await,
            Some(Ok(42))
        );
        assert_eq!(
            connect(limit, &c, ready(Err::<(), _>("E_LIMIT_EXCEEDED"))).await,
            Some(Err("E_LIMIT_EXCEEDED"))
        );
        assert!(within_budget(&c));
        let (tx, rx) = tokio::sync::oneshot::channel::<()>();
        let cutoff = Instant::now() + Duration::from_millis(10);
        assert!(
            tokio::time::timeout_at(limit.into(), connect(cutoff, &c, rx))
                .await
                .unwrap()
                .is_none()
        );
        assert!(tx.is_closed());
        assert!(!within_budget(&c));
        assert_eq!(connect(cutoff, &c, ready(42)).await, None);
        assert_eq!(c.sessions_err.load(Ordering::Relaxed), 2);
        assert_eq!(c.workload_deadlines.load(Ordering::Relaxed), 2);
        assert!(
            complete(cutoff, &c, ready("closed"), ready(Ok(())))
                .await
                .is_err()
        );
        assert_eq!(c.workload_deadlines.load(Ordering::Relaxed), 3);
    }

    #[tokio::test]
    async fn completion_requires_ack_before_close_or_deadline() {
        let counters = Counters::default();
        let limit = Instant::now() + Duration::from_secs(2);
        complete(limit, &counters, pending::<String>(), ready(Ok(())))
            .await
            .unwrap();
        assert_eq!(
            complete(
                limit,
                &counters,
                pending::<String>(),
                ready(Err("reset".into()))
            )
            .await
            .unwrap_err()
            .to_string(),
            "reset"
        );
        assert_eq!(
            complete(limit, &counters, ready("idle timeout"), pending())
                .await
                .unwrap_err()
                .to_string(),
            "connection closed before stream completion: idle timeout"
        );
        let cutoff = Instant::now() + Duration::from_millis(10);
        let stalled = tokio::time::timeout_at(
            limit.into(),
            complete(cutoff, &counters, pending::<String>(), pending()),
        )
        .await
        .unwrap();
        assert_eq!(
            stalled.unwrap_err().to_string(),
            "stream workload deadline elapsed"
        );
        assert_eq!(
            complete(cutoff, &counters, pending::<String>(), ready(Ok(())))
                .await
                .unwrap_err()
                .to_string(),
            "stream workload deadline elapsed"
        );
    }
}
