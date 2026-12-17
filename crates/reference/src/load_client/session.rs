use super::latency_probe::{monotonic_ns, write_stamp};
use super::session_admission::{
    count_refused_after_accept, is_admission_refusal, refused_after_accept,
};
use super::stream_timer::{final_stream_slot, stream_tick};
use super::*;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::{Duration, Instant};

pub(super) struct SessionLoad {
    pub(super) diagnostic_index: usize,
    pub(super) stream_phase: Duration,
    pub(super) clock: Option<deadline::Clock>,
    pub(super) reader: Option<String>,
    pub(super) schedule: DatagramSchedule,
    pub(super) datagrams_per_sec: u64,
    pub(super) streams_per_sec: u64,
    pub(super) payload_bytes: usize,
    pub(super) latency: Option<Arc<LatencyProbe>>,
}

pub(super) async fn run_session(
    conn: wtransport::Connection,
    duration: Duration,
    load: SessionLoad,
    counters: &Counters,
) {
    let SessionLoad {
        diagnostic_index,
        stream_phase,
        clock,
        reader,
        mut schedule,
        datagrams_per_sec,
        streams_per_sec,
        payload_bytes,
        latency,
    } = load;
    let initial_index = schedule.index;
    let start = schedule.window_start(Instant::now(), clock.is_some());
    let mut diagnostic = super::schedule_diagnostics::SessionDiagnostic::new(
        counters.diagnostics.as_ref(),
        diagnostic_index,
        schedule,
        start,
        duration,
        datagrams_per_sec,
        streams_per_sec,
        stream_phase,
        schedule.index.saturating_sub(initial_index),
    );
    let mut end_reason = super::schedule_diagnostics::EndReason::WindowElapsed;
    let mut sent = 0u64;
    let mut selected = false;
    let mut stream_sequence = 0u64;
    let mut datagram_sequence = 0u64;
    let mut st_ticker = super::stream_timer::interval(start + stream_phase, streams_per_sec);
    let stream_interval = st_ticker.period();
    // Reuse the payload buffer, stamping each datagram's unique prefix.
    let mut padded = vec![b'x'; payload_bytes];
    let end = start + duration;
    let mut last_slot = final_stream_slot(start + stream_phase, stream_interval, end);
    let mut stream_done = false;
    let direct = if let Some(clock) = clock {
        let Some(reg) = clock.start_session(
            schedule,
            end,
            datagrams_per_sec,
            conn.clone(),
            reader.clone(),
        ) else {
            conn.close(0u32.into(), b"load clock unavailable");
            diagnostic.finish(
                super::schedule_diagnostics::EndReason::ClockUnavailable,
                schedule,
                start.elapsed(),
            );
            return;
        };
        Some(reg)
    } else {
        None
    };
    let mut first_datagram_due = (direct.is_none() && schedule.burst > 0)
        .then(|| schedule.deadline().saturating_duration_since(start));
    loop {
        let elapsed = start.elapsed();
        if !session_load_pending(elapsed, duration, first_datagram_due) {
            break;
        }

        let next_wake = if direct.is_some() || schedule.burst == 0 {
            end
        } else {
            schedule.deadline().min(end)
        };
        tokio::select! {
            reason = conn.closed() => {
                if is_admission_refusal(&reason) {
                    count_refused_after_accept(counters, &reason);
                    diagnostic.finish(super::schedule_diagnostics::EndReason::Refused, schedule, start.elapsed());
                    return;
                }
                end_reason = super::schedule_diagnostics::EndReason::PeerClosed;
                break;
            }
            _ = tokio::time::sleep_until(next_wake.into()) => {
                if direct.is_some() || schedule.burst == 0 { break; }
                if !timer_send_allowed(schedule.deadline(), end, Instant::now(), first_datagram_due.is_some()) {
                    end_reason = if Instant::now() >= end {
                        super::schedule_diagnostics::EndReason::WindowElapsed
                    } else { super::schedule_diagnostics::EndReason::TimerStopped };
                    break;
                }
                first_datagram_due = None;
                diagnostic.datagram_tick(schedule, end, Instant::now());
                let intended_ns = schedule.intended_ns();
                if let Some(probe) = latency.as_ref() {
                    probe.send_events.fetch_add(1, Ordering::Relaxed);
                }
                let mut first_actual_ns = 0u64;
                let mut last_actual_ns = 0u64;
                for burst_index in 0..schedule.burst {
                    let outcome = if let Some(id) = &reader {
                        if !reader_slot_available(sent, datagrams_per_sec, duration, start.elapsed()) { break; }
                        conn.send_datagram(format!("{id}:{sent}").as_bytes())
                    } else if payload_bytes > 0 {
                        if let Some(probe) = latency.as_ref() {
                            let actual_ns = monotonic_ns();
                            write_stamp(&mut padded, intended_ns, actual_ns, datagram_sequence);
                            datagram_sequence += 1;
                            if burst_index == 0 {
                                first_actual_ns = actual_ns;
                                probe
                                    .schedule_lag
                                    .record_signed(actual_ns as i64 - intended_ns as i64);
                            }
                            last_actual_ns = actual_ns;
                        } else {
                            let header = format!("load:datagram:{}:", next_probe_id());
                            let n = header.len().min(padded.len());
                            padded[..n].copy_from_slice(&header.as_bytes()[..n]);
                        }
                        conn.send_datagram(&padded)
                    } else {
                        let payload = format!("load:datagram:{}", next_probe_id());
                        conn.send_datagram(payload.as_bytes())
                    };
                    diagnostic.datagram_result(outcome.is_ok());
                    record_datagram(counters, &mut sent, payload_bytes, outcome.is_ok());
                }
                if let Some(probe) = latency.as_ref() {
                    probe
                        .burst_spread
                        .record_signed(last_actual_ns as i64 - first_actual_ns as i64);
                }
                schedule.index += 1;
                let previous_index = schedule.index;
                let skipped = schedule.catch_up(Instant::now());
                diagnostic.datagram_cursor(schedule, previous_index);
                if skipped > 0 {
                    counters.skipped.fetch_add(skipped, Ordering::Relaxed);
                    if let Some(probe) = latency.as_ref() {
                        probe.ticks_skipped.fetch_add(skipped, Ordering::Relaxed);
                    }
                }
            }
            received = conn.receive_datagram(), if elapsed < duration => {
                match received {
                    Ok(datagram) => super::session_receive::account(
                        datagram.as_ref(), reader.as_ref(), direct.as_ref(), &mut sent,
                        &mut selected, duration, start, latency.as_deref(), counters,
                    ),
                    Err(e) => {
                        // A refusal close fails this read too, and `select!`
                        // may pick it over the `closed()` branch above.
                        if refused_after_accept(&conn).await {
                            count_refused_after_accept(counters, &e);
                            diagnostic.finish(super::schedule_diagnostics::EndReason::Refused, schedule, start.elapsed());
                            return;
                        }
                        end_reason = super::schedule_diagnostics::EndReason::ReceiveFailed;
                        break;
                    }
                }
            }
            due = stream_tick(&mut st_ticker, last_slot), if streams_per_sec > 0 && !stream_done && elapsed < duration => {
                let now = Instant::now();
                stream_done = last_slot.is_some() || now >= end;
                if now >= end {
                    diagnostic.stream_deadline(due, start + stream_phase, stream_interval, now, end);
                    continue;
                }
                let next = due + stream_interval;
                last_slot = if now < next { final_stream_slot(next, stream_interval, end) } else { None };
                if let Some(stats) = &counters.soak { stats.streams.begin(); }
                let is_uni = stream_sequence.is_multiple_of(2);
                diagnostic.stream_begin(due, start + stream_phase, stream_interval, now, is_uni);
                let result = if is_uni {
                    let payload = format!("{LOAD_UNI_PREFIX}{}", next_probe_id()).into_bytes();
                    match conn.open_uni().await {
                        Ok(opening) => match opening.await {
                            Ok(mut send) => {
                                counters.streams_opened.fetch_add(1, Ordering::Relaxed);
                                counters.load_streams_opened.fetch_add(1, Ordering::Relaxed);
                                diagnostic.stream_opened();
                                #[cfg(test)]
                                super::schedule_diagnostics::test_gate(counters, super::schedule_diagnostics::GatePoint::AfterOpen).await;
                                match send.write_all(&payload).await {
                                    Ok(()) => {
                                        diagnostic.stream_written();
                                        #[cfg(test)]
                                        super::schedule_diagnostics::test_gate(counters, super::schedule_diagnostics::GatePoint::AfterWrite).await;
                                        match send.finish().await {
                                            Ok(()) => Ok::<(), Box<dyn std::error::Error + Send + Sync>>(()),
                                            Err(e) => Err(Box::new(e) as Box<dyn std::error::Error + Send + Sync>),
                                        }
                                    },
                                    Err(e) => Err(Box::new(e) as Box<dyn std::error::Error + Send + Sync>),
                                }
                            }
                            Err(e) => Err(Box::new(e) as Box<dyn std::error::Error + Send + Sync>),
                        },
                        Err(e) => Err(Box::new(e) as Box<dyn std::error::Error + Send + Sync>),
                    }
                } else {
                    let payload = format!("{LOAD_BIDI_PREFIX}{}", next_probe_id()).into_bytes();
                    match conn.open_bi().await {
                        Ok(opening) => match opening.await {
                            Ok((mut send, _recv)) => {
                                counters.streams_opened.fetch_add(1, Ordering::Relaxed);
                                counters.load_streams_opened.fetch_add(1, Ordering::Relaxed);
                                diagnostic.stream_opened();
                                #[cfg(test)]
                                super::schedule_diagnostics::test_gate(counters, super::schedule_diagnostics::GatePoint::AfterOpen).await;
                                match send.write_all(&payload).await {
                                    Ok(()) => {
                                        diagnostic.stream_written();
                                        #[cfg(test)]
                                        super::schedule_diagnostics::test_gate(counters, super::schedule_diagnostics::GatePoint::AfterWrite).await;
                                        match send.finish().await {
                                            Ok(()) => Ok::<(), Box<dyn std::error::Error + Send + Sync>>(()),
                                            Err(e) => Err(Box::new(e) as Box<dyn std::error::Error + Send + Sync>),
                                        }
                                    },
                                    Err(e) => Err(Box::new(e) as Box<dyn std::error::Error + Send + Sync>),
                                }
                            }
                            Err(e) => Err(Box::new(e) as Box<dyn std::error::Error + Send + Sync>),
                        },
                        Err(e) => Err(Box::new(e) as Box<dyn std::error::Error + Send + Sync>),
                    }
                };
                diagnostic.stream_result(result.is_ok());
                if let Some(stats) = &counters.soak { stats.streams.finish(result.is_ok()); }
                stream_sequence = stream_sequence.wrapping_add(1);
                if let Err(e) = result {
                    if refused_after_accept(&conn).await {
                        if let Some(stats) = &counters.soak { stats.refused_streams.fetch_add(1, Ordering::Relaxed); }
                        count_refused_after_accept(counters, &e);
                        diagnostic.finish(super::schedule_diagnostics::EndReason::Refused, schedule, start.elapsed());
                        return;
                    }
                    counters.streams_err.fetch_add(1, Ordering::Relaxed);
                    eprintln!("load-client: stream workload failed: {e}");
                }
            }
        }
    }
    // Capture the workload stop before drain or connection shutdown can extend elapsed time.
    diagnostic.finish(end_reason, schedule, start.elapsed());
    if let Some(probe) = latency.as_ref() {
        probe.record_drive(start.elapsed().as_nanos() as u64);
    }
    if let Some(reg) = direct {
        sent = reg.complete();
    }
    if let Some(id) = reader.filter(|_| selected) {
        println!("reader-final {id} {sent}");
    }
    tokio::time::sleep(LOAD_DRAIN_GRACE).await;
    // Shutdown state machine: stop (loop exited) → close → wait-for-closed (timeout).
    conn.close(0u32.into(), b"load test done");
    if tokio::time::timeout(CLOSE_TIMEOUT, conn.closed())
        .await
        .is_ok()
    {
        diagnostic.cleanup_complete();
    }
}
