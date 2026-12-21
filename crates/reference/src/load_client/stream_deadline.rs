use std::time::Instant;

type Failure = Box<dyn std::error::Error + Send + Sync>;

/// A single run-wide cutoff includes opening, writing and waiting for peer ACK.
/// No stage (or later stream) receives a fresh timeout.
pub(super) async fn complete(
    cutoff: Instant,
    closed: impl std::future::Future,
    operation: impl std::future::Future<Output = Result<(), Failure>>,
) -> Result<(), Failure> {
    if Instant::now() >= cutoff {
        return Err("stream workload deadline elapsed".into());
    }
    tokio::select! {
        biased;
        _ = tokio::time::sleep_until(cutoff.into()) => Err("stream workload deadline elapsed".into()),
        _ = closed => Err("connection closed before stream completion".into()),
        result = operation => result,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::future::{pending, ready};
    use std::time::Duration;

    #[tokio::test]
    async fn completion_requires_ack_before_close_or_deadline() {
        let limit = Instant::now() + Duration::from_secs(2);
        complete(limit, pending::<()>(), ready(Ok(())))
            .await
            .unwrap();
        assert_eq!(
            complete(limit, pending::<()>(), ready(Err("reset".into())))
                .await
                .unwrap_err()
                .to_string(),
            "reset"
        );
        assert_eq!(
            complete(limit, ready(()), pending())
                .await
                .unwrap_err()
                .to_string(),
            "connection closed before stream completion"
        );
        let cutoff = Instant::now() + Duration::from_millis(10);
        let stalled =
            tokio::time::timeout_at(limit.into(), complete(cutoff, pending::<()>(), pending()))
                .await
                .unwrap();
        assert_eq!(
            stalled.unwrap_err().to_string(),
            "stream workload deadline elapsed"
        );
        assert_eq!(
            complete(cutoff, pending::<()>(), ready(Ok(())))
                .await
                .unwrap_err()
                .to_string(),
            "stream workload deadline elapsed"
        );
    }
}
