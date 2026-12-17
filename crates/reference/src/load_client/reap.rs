// Join-window reaping: poll, capture each unfinished handle's packed
// (phase, time) pair before abort, then account join outcomes. Ordering and
// counter logic are unchanged from run.rs.
use super::*;
use std::time::{Duration, Instant};

pub(super) async fn reap(
    handles: Vec<tokio::task::JoinHandle<()>>,
    grace: Duration,
    after_abort: Duration,
    join: Option<&join_diagnostics::JoinTasks>,
) -> Result<(), String> {
    let deadline = Instant::now() + grace;
    while handles.iter().any(|h| !h.is_finished()) && Instant::now() < deadline {
        tokio::time::sleep(
            JOIN_POLL_INTERVAL.min(deadline.saturating_duration_since(Instant::now())),
        )
        .await;
    }
    let scan_started = Instant::now();
    // Capture each unfinished handle's packed (phase, time) pair right
    // before its abort; no separate scan of all records before the abort.
    let cutoff_age_ns = join.map(|_| join_diagnostics::age_ns());
    let mut waits: Option<Vec<join_diagnostics::Wait>> =
        join.map(|_| Vec::with_capacity(handles.len()));
    let mut overdue = 0;
    for (index, handle) in handles.iter().enumerate() {
        if !handle.is_finished() {
            overdue += 1;
            if let (Some(tasks), Some(waits)) = (join, waits.as_mut()) {
                waits.push(join_diagnostics::capture(tasks, index));
            }
            handle.abort();
        }
    }
    // Scan duration covers capture+abort only, not the join outcome waits.
    let scan_ns = scan_started.elapsed().as_nanos() as u64;
    let until = tokio::time::Instant::now() + after_abort;
    let (mut panics, mut cancelled, mut pending) = (0, 0, 0);
    // Outcome labels are index-aligned with handles; tracked only when the
    // diagnostic is enabled.
    let mut labels: Option<Vec<&'static str>> = join.map(|_| Vec::with_capacity(handles.len()));
    for handle in handles {
        match tokio::time::timeout_at(until, handle).await {
            Ok(Ok(())) => {
                if let Some(labels) = &mut labels {
                    labels.push("completed");
                }
            }
            Ok(Err(e)) if e.is_panic() => {
                panics += 1;
                if let Some(labels) = &mut labels {
                    labels.push("panicked");
                }
            }
            Ok(Err(_)) => {
                cancelled += 1;
                if let Some(labels) = &mut labels {
                    labels.push("cancelled");
                }
            }
            Err(_) => {
                pending += 1;
                if let Some(labels) = &mut labels {
                    labels.push("pending");
                }
            }
        }
    }
    if overdue + panics + cancelled + pending != 0 {
        // The primary incomplete-tasks error is preserved verbatim; enabled
        // diagnostics append one bounded compact suffix. Disabled
        // diagnostics build no waits/labels vectors and run no capture at
        // all. An enabled reap allocates two temporary vectors (waits and
        // labels), each capacity handles.len(), on every call including a
        // fully successful join, plus one capture per unfinished handle;
        // records are capped at MAX_JOIN_RECORDS (4,096) per run and handles
        // beyond that cap are counted as noRecord, never silently skipped.
        let primary = format!(
            "load-client: incomplete tasks: overdue={overdue} panicked={panics} cancelled={cancelled} pending={pending}"
        );
        if let (Some(tasks), Some(waits)) = (join, waits.as_ref()) {
            let suffix = join_diagnostics::suffix(
                tasks,
                cutoff_age_ns.unwrap_or_default(),
                scan_ns,
                waits,
                |index| {
                    labels
                        .as_ref()
                        .and_then(|labels| labels.get(index).copied())
                        .unwrap_or("unknown")
                },
            );
            return Err(format!("{primary} | {suffix}"));
        }
        return Err(primary);
    }
    Ok(())
}
