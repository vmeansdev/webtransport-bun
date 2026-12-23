use std::time::{Duration, Instant};
use tokio::time::interval_at;

// A millisecond timer can coalesce a ramped stream's last legal slot
// with the exclusive stop timer. Only arm a precision wake for that slot.
// The interval still owns all other ticks, including skipped ones.
const WAKE_MARGIN: Duration = Duration::from_millis(3);

pub(super) fn final_stream_slot(due: Instant, period: Duration, end: Instant) -> Option<Instant> {
    let left = end.checked_duration_since(due)?;
    (!left.is_zero() && left <= period && left <= WAKE_MARGIN).then_some(due)
}

pub(super) async fn stream_tick(
    ticker: &mut tokio::time::Interval,
    last: Option<Instant>,
) -> Instant {
    let Some(due) = last else {
        return ticker.tick().await.into_std();
    };
    tokio::time::sleep_until((due - WAKE_MARGIN).into()).await;
    while Instant::now() < due {
        tokio::task::yield_now().await;
    }
    due
}

pub(super) fn interval(first: Instant, streams_per_sec: u64) -> tokio::time::Interval {
    let stream_interval = if streams_per_sec > 0 {
        Duration::from_secs_f64(1.0 / streams_per_sec as f64)
    } else {
        Duration::from_secs(3600)
    };

    // Do not release every ramped stream on the same initial tick.
    let mut st_ticker = interval_at(first.into(), stream_interval);
    st_ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

    st_ticker
}
