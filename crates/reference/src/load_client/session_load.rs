// Session-side load types and the final drain -> close -> wait-for-closed
// cleanup sequence, moved out of run_session verbatim: ordering, marks,
// timeouts and diagnostic hooks are unchanged.
use super::*;
use std::sync::Arc;
use std::time::{Duration, Instant};

pub(super) struct SessionLoad {
    pub(super) stream_deadline: Instant,
    pub(super) diagnostic_index: usize,
    pub(super) stream_phase: Duration,
    pub(super) clock: Option<deadline::Clock>,
    pub(super) reader: Option<String>,
    pub(super) schedule: DatagramSchedule,
    pub(super) datagrams_per_sec: u64,
    pub(super) streams_per_sec: u64,
    pub(super) payload_bytes: usize,
    pub(super) latency: Option<Arc<LatencyProbe>>,
    pub(super) join: Option<Arc<join_diagnostics::TaskJoinRecord>>,
}

// The mark handle must be Sync: &dyn Fn(u64) alone makes the held-across-
// await future !Send, so the borrow only becomes Send for (dyn Fn + Sync).
pub(super) type PhaseMark<'a> = &'a (dyn Fn(u64) + Sync);

/// Grouped inputs for [`finish_session`]; the field set, order of use and
/// semantics match the previous parameter list exactly (grouping only
/// removes the arity lint without weakening any check).
pub(super) struct SessionFinish<'a> {
    pub(super) schedule: DatagramSchedule,
    pub(super) start: Instant,
    pub(super) latency: Option<Arc<LatencyProbe>>,
    pub(super) reader: Option<String>,
    pub(super) mark: PhaseMark<'a>,
    pub(super) closes: &'a close_outcome::CloseOutcomes,
}

pub(super) async fn finish_session(
    conn: wtransport::Connection,
    diagnostic: &mut super::schedule_diagnostics::SessionDiagnostic<'_>,
    end_reason: super::schedule_diagnostics::EndReason,
    direct: Option<super::deadline::Registration>,
    selected: bool,
    mut sent: u64,
    finish: SessionFinish<'_>,
) {
    let SessionFinish {
        schedule,
        start,
        latency,
        reader,
        mark,
        closes,
    } = finish;
    mark(join_diagnostics::WORKLOAD_END);
    diagnostic.finish(end_reason, schedule, start.elapsed());
    if let Some(probe) = latency.as_ref() {
        probe.record_drive(start.elapsed().as_nanos() as u64);
    }
    mark(join_diagnostics::DIRECT_COMPLETE);
    if let Some(reg) = direct {
        sent = reg.complete();
    }
    if let Some(id) = reader.filter(|_| selected) {
        println!("reader-final {id} {sent}");
    }
    mark(join_diagnostics::DRAIN);
    tokio::time::sleep(LOAD_DRAIN_GRACE).await;
    // Shutdown state machine: stop (loop exited) → close → wait-for-closed (timeout).
    mark(join_diagnostics::CLOSE);
    if closes.close(&conn).await {
        diagnostic.cleanup_complete();
    }
}

/// Marker: the clock-unavailable path already finished the session; the
/// caller must return. Statements and ordering are verbatim from run_session.
pub(super) struct SessionEnded;

/// Grouped inputs for [`start_direct`]; same field set and semantics as the
/// previous parameter list, grouped to keep the signature within clippy's
/// arity limit.
pub(super) struct DirectStart<'a, 'd> {
    pub(super) clock: Option<deadline::Clock>,
    pub(super) schedule: DatagramSchedule,
    pub(super) end: Instant,
    pub(super) conn: &'a wtransport::Connection,
    pub(super) reader: &'a Option<String>,
    pub(super) datagrams_per_sec: u64,
    pub(super) mark: PhaseMark<'a>,
    pub(super) diagnostic: &'a mut super::schedule_diagnostics::SessionDiagnostic<'d>,
    pub(super) start: Instant,
}

impl deadline::Clock {
    fn start_session(
        self,
        schedule: DatagramSchedule,
        start: Instant,
        end: Instant,
        rate: u64,
        sender: wtransport::Connection,
        token: Option<String>,
    ) -> Option<deadline::Registration> {
        // One buffer for the session's datagrams: this runs on the load clock's
        // thread once per datagram.
        let mut payload = String::new();
        self.register_rate(schedule, start, end, rate, move |sequence| {
            let bytes = match &token {
                Some(id) => text_payload(&mut payload, format_args!("{id}:{sequence}")),
                None => text_payload(
                    &mut payload,
                    format_args!("load:datagram:{}", next_probe_id()),
                ),
            };
            sender.send_datagram(bytes).is_ok()
        })
    }
}

pub(super) fn start_direct(
    args: DirectStart<'_, '_>,
) -> Result<Option<deadline::Registration>, SessionEnded> {
    let DirectStart {
        clock,
        schedule,
        end,
        conn,
        reader,
        datagrams_per_sec,
        mark,
        diagnostic,
        start,
    } = args;
    if let Some(clock) = clock {
        let Some(reg) = clock.start_session(
            schedule,
            start,
            end,
            datagrams_per_sec,
            conn.clone(),
            reader.clone(),
        ) else {
            mark(join_diagnostics::WORKLOAD_END);
            mark(join_diagnostics::CLOSE);
            conn.close(0u32.into(), b"load clock unavailable");
            diagnostic.finish(
                super::schedule_diagnostics::EndReason::ClockUnavailable,
                schedule,
                start.elapsed(),
            );
            return Err(SessionEnded);
        };
        Ok(Some(reg))
    } else {
        Ok(None)
    }
}

pub(super) fn start_driver(
    counters: &Arc<Counters>,
    options: &RunOptions<'_>,
) -> std::io::Result<Option<deadline::Driver>> {
    let clocked = options.mode == ClientMode::Load
        && counters.diagnostics.is_none()
        && deadline::eligible(
            options.arrival,
            options.latency_stamp,
            options.payload_bytes,
            options.datagrams_per_sec,
            options.streams_per_sec,
        );
    clocked
        .then(|| deadline::Driver::start(options.num_sessions, counters.clone()))
        .transpose()
}
