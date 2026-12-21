use super::*;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};
use wtransport::Endpoint;

pub(super) async fn run_reconnect_worker(
    endpoint: Arc<Endpoint<wtransport::endpoint::endpoint_side::Client>>,
    url: String,
    deadline: Instant,
    reconnect_hold: Duration,
    counters: Arc<Counters>,
    join: Option<Arc<join_diagnostics::TaskJoinRecord>>,
) {
    let mark = |phase: u64| {
        if let Some(record) = &join {
            record.mark(phase);
        }
    };
    mark(join_diagnostics::LAUNCH);
    let mut successful_connects = 0u64;

    while Instant::now() < deadline {
        if let Some(stats) = &counters.soak {
            stats.sessions.fetch_add(1, Ordering::Relaxed);
        }
        mark(join_diagnostics::CONNECT);
        match endpoint.connect(&url).await {
            Ok(conn) => {
                counters.sessions_ok.fetch_add(1, Ordering::Relaxed);
                mark(join_diagnostics::CONNECT_READY);
                if successful_connects > 0 {
                    counters.reconnects_ok.fetch_add(1, Ordering::Relaxed);
                }
                successful_connects = successful_connects.saturating_add(1);
                run_probe_suite(&conn, counters.as_ref(), join.as_deref()).await;
                let remaining = deadline.saturating_duration_since(Instant::now());
                let hold = reconnect_hold.min(remaining);
                if !hold.is_zero() {
                    mark(join_diagnostics::WORKLOAD_START);
                    tokio::time::sleep(hold).await;
                    mark(join_diagnostics::WORKLOAD_END);
                }
                mark(join_diagnostics::CLOSE);
                conn.close(0u32.into(), b"reconnect churn cycle complete");
                let _ = tokio::time::timeout(CLOSE_TIMEOUT, conn.closed()).await;
            }
            Err(e) => {
                counters.sessions_err.fetch_add(1, Ordering::Relaxed);
                eprintln!("load-client: reconnect connect failed: {e}");
                let backoff =
                    RECONNECT_ERROR_BACKOFF.min(deadline.saturating_duration_since(Instant::now()));
                if !backoff.is_zero() {
                    mark(join_diagnostics::RAMP);
                    tokio::time::sleep(backoff).await;
                }
            }
        }
    }
}
