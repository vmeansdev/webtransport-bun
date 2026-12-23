//! A stream open that waits for a slot, up to a deadline.

use crate::error::{PeerCause, WtCode, WtError, WtResult};
use crate::session_registry::OpenAttempt;
use std::future::Future;
use tokio::time::{Duration, Instant, sleep};

/// The peer's stream credit has no wakeup, so an open it holds back is tried
/// again after this long, doubling up to [`MAX_CREDIT_BACKOFF`].
const FIRST_CREDIT_BACKOFF: Duration = Duration::from_millis(2);
const MAX_CREDIT_BACKOFF: Duration = Duration::from_millis(64);

/// Runs `open` until it succeeds, fails for another reason than a stream
/// limit, or `timeout_ms` has passed. `watch_slots` starts watching for a slot
/// before each try, so one given back meanwhile is not missed; what it returns
/// waits for that slot, until the deadline, if the try is refused at a local
/// limit.
/// No slot is held while waiting for the peer's credit, so a slow peer cannot
/// keep one from another session.
pub(crate) async fn open_within<T, Open, Watch, Freed>(
    timeout_ms: u32,
    mut attempt: OpenAttempt,
    mut open: impl FnMut(OpenAttempt) -> Open,
    mut watch_slots: impl FnMut() -> Watch,
) -> WtResult<T>
where
    Open: Future<Output = WtResult<T>>,
    Watch: FnOnce(Instant) -> Freed,
    Freed: Future<Output = WtResult<()>>,
{
    let deadline = Instant::now() + Duration::from_millis(timeout_ms.into());
    let mut backoff = FIRST_CREDIT_BACKOFF;
    loop {
        let slot_freed = watch_slots();
        let refusal = match open(attempt).await {
            Err(refusal) if refusal.code == WtCode::ELimitExceeded => refusal,
            settled => return settled,
        };
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(timed_out(timeout_ms));
        }
        if refusal.peer == Some(PeerCause::NoStreamCredit) {
            sleep(backoff.min(left)).await;
            backoff = (backoff * 2).min(MAX_CREDIT_BACKOFF);
            continue;
        }
        attempt = OpenAttempt::AfterRefusal;
        match slot_freed(deadline).await {
            Err(error) if error.code == WtCode::EBackpressureTimeout => {
                return Err(timed_out(timeout_ms));
            }
            waited => waited?,
        }
    }
}

fn timed_out(timeout_ms: u32) -> WtError {
    WtError::new(
        WtCode::EBackpressureTimeout,
        format!("waitUntilAvailable timed out after {timeout_ms}ms"),
    )
}

#[cfg(test)]
#[path = "stream_open_wait_tests.rs"]
mod tests;
