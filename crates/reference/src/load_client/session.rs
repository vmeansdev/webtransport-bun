use super::latency_probe::{monotonic_ns, read_stamp, write_stamp};
use super::*;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::time::interval_at;

pub(super) struct SessionLoad {
    pub(super) stream_phase: Duration,
    pub(super) clock: Option<deadline::Clock>,
    pub(super) reader: Option<String>,
    pub(super) schedule: DatagramSchedule,
    pub(super) datagrams_per_sec: u64,
    pub(super) streams_per_sec: u64,
    pub(super) payload_bytes: usize,
    pub(super) latency: Option<Arc<LatencyProbe>>,
}

/// Close code the native server sends when it refuses a session at
/// `maxSessions` (`LIMIT_EXCEEDED_CLOSE_CODE` in crates/native/src/lib.rs).
const LIMIT_EXCEEDED_CLOSE_CODE: u64 = 3992;

/// After a stream or datagram on a just-accepted session fails, wait briefly
/// for the session's close reason: at capacity the server closes it with
/// E_LIMIT_EXCEEDED, and that close can arrive after the client's first
/// stream already failed with "not connected".
async fn refused_after_accept(conn: &wtransport::Connection) -> bool {
    match tokio::time::timeout(Duration::from_millis(500), conn.closed()).await {
        Ok(reason) => is_admission_refusal(&reason),
        Err(_) => false,
    }
}

/// Move a session counted at `connect()` from ok to refused.
///
/// At capacity the server accepts the CONNECT and then closes the connection
/// with E_LIMIT_EXCEEDED, so `connect()` can return before that close lands.
/// Every path that sees the session end has to come through here, or the
/// overload gate reads the refusal as an admission beyond the cap.
pub(super) fn count_refused_after_accept(counters: &Counters, detail: &dyn std::fmt::Display) {
    counters.sessions_ok.fetch_sub(1, Ordering::Relaxed);
    counters.sessions_err.fetch_add(1, Ordering::Relaxed);
    eprintln!("load-client: session refused after CONNECT accept: {detail}");
}

fn is_admission_refusal(reason: &wtransport::error::ConnectionError) -> bool {
    matches!(
        reason,
        wtransport::error::ConnectionError::ApplicationClosed(close)
            if close.code().into_inner() == LIMIT_EXCEEDED_CLOSE_CODE
    )
}

pub(super) async fn run_session(
    conn: wtransport::Connection,
    duration: Duration,
    load: SessionLoad,
    counters: &Counters,
) {
    let SessionLoad {
        stream_phase,
        clock,
        reader,
        mut schedule,
        datagrams_per_sec,
        streams_per_sec,
        payload_bytes,
        latency,
    } = load;
    let start = schedule.window_start(Instant::now(), clock.is_some());
    let mut sent = 0u64;
    let mut selected = false;
    let mut stream_sequence = 0u64;
    let mut datagram_sequence = 0u64;
    let stream_interval = if streams_per_sec > 0 {
        Duration::from_secs_f64(1.0 / streams_per_sec as f64)
    } else {
        Duration::from_secs(3600)
    };

    // Do not release every ramped stream on the same initial tick.
    let mut st_ticker = interval_at((start + stream_phase).into(), stream_interval);
    st_ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

    // Padded template for bandwidth runs; the per-datagram id is stamped over
    // the prefix region so every payload stays unique without a fresh alloc.
    let mut padded = if payload_bytes > 0 {
        vec![b'x'; payload_bytes]
    } else {
        Vec::new()
    };

    let end = start + duration;
    let direct = if let Some(clock) = clock {
        let Some(reg) = clock.start_session(
            schedule,
            end,
            datagrams_per_sec,
            conn.clone(),
            reader.clone(),
        ) else {
            conn.close(0u32.into(), b"load clock unavailable");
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
                    return;
                }
                break;
            }
            _ = tokio::time::sleep_until(next_wake.into()) => {
                if direct.is_some() || schedule.burst == 0 { break; }
                if !timer_send_allowed(schedule.deadline(), end, Instant::now(), first_datagram_due.is_some()) {
                    break;
                }
                first_datagram_due = None;
                let intended_ns = schedule.intended_ns();
                if let Some(probe) = latency.as_ref() {
                    probe.send_events.fetch_add(1, Ordering::Relaxed);
                }
                let mut first_actual_ns = 0u64;
                let mut last_actual_ns = 0u64;
                for burst_index in 0..schedule.burst {
                    let outcome = if let Some(id) = &reader {
                        if start.elapsed() >= duration { break; }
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
                    record_datagram(counters, &mut sent, payload_bytes, outcome.is_ok());
                }
                if let Some(probe) = latency.as_ref() {
                    probe
                        .burst_spread
                        .record_signed(last_actual_ns as i64 - first_actual_ns as i64);
                }
                schedule.index += 1;
                let skipped = schedule.catch_up(Instant::now());
                if skipped > 0 {
                    counters.skipped.fetch_add(skipped, Ordering::Relaxed);
                    if let Some(probe) = latency.as_ref() {
                        probe.ticks_skipped.fetch_add(skipped, Ordering::Relaxed);
                    }
                }
            }
            received = conn.receive_datagram(), if elapsed < duration => {
                match received {
                    Ok(datagram) => {
                        if let Some(id) = &reader {
                            if let Some(reg) = &direct { sent = reg.sent(); }
                            if selected || !valid_echo(&datagram, id, sent, start.elapsed() < duration) {
                                counters.datagrams_err.fetch_add(1, Ordering::Relaxed);
                            } else {
                                selected = true;
                            }
                        }
                        counters.datagrams_received.fetch_add(1, Ordering::Relaxed);
                        counters
                            .datagram_bytes_received
                            .fetch_add(datagram.as_ref().len() as u64, Ordering::Relaxed);
                        if let Some(probe) = latency.as_ref() {
                            // The server echoes the same payload back, so the
                            // stamp is the one this process wrote — round-trip
                            // time against a single clock, no cross-process
                            // assumption anywhere in it. The server adds one
                            // field on the way out, its own send instant, which
                            // splits that round trip into legs.
                            match read_stamp(datagram.as_ref()) {
                                Some(stamp) => {
                                    let now = monotonic_ns() as i64;
                                    probe.rtt.record_signed(now - stamp.actual_ns as i64);
                                    if stamp.echo_actual_ns == 0 {
                                        probe
                                            .echo_missing_echo_instant
                                            .fetch_add(1, Ordering::Relaxed);
                                    } else {
                                        probe
                                            .egress
                                            .record_signed(now - stamp.echo_actual_ns as i64);
                                        probe.upstream_plus_turnaround.record_signed(
                                            stamp.echo_actual_ns as i64 - stamp.actual_ns as i64,
                                        );
                                    }
                                }
                                None => {
                                    probe.echo_unstamped.fetch_add(1, Ordering::Relaxed);
                                }
                            }
                        }
                    }
                    Err(e) => {
                        // A refusal close fails this read too, and `select!`
                        // may pick it over the `closed()` branch above.
                        if refused_after_accept(&conn).await {
                            count_refused_after_accept(counters, &e);
                            return;
                        }
                        break;
                    }
                }
            }
            _ = st_ticker.tick(), if streams_per_sec > 0 && elapsed < duration => {
                if Instant::now() >= end { continue; }
                let result = if stream_sequence.is_multiple_of(2) {
                    let payload = format!("{LOAD_UNI_PREFIX}{}", next_probe_id()).into_bytes();
                    match conn.open_uni().await {
                        Ok(opening) => match opening.await {
                            Ok(mut send) => {
                                counters.streams_opened.fetch_add(1, Ordering::Relaxed);
                                counters.load_streams_opened.fetch_add(1, Ordering::Relaxed);
                                match send.write_all(&payload).await {
                                    Ok(()) => match send.finish().await {
                                        Ok(()) => Ok::<(), Box<dyn std::error::Error + Send + Sync>>(()),
                                        Err(e) => Err(Box::new(e) as Box<dyn std::error::Error + Send + Sync>),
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
                                match send.write_all(&payload).await {
                                    Ok(()) => match send.finish().await {
                                        Ok(()) => Ok::<(), Box<dyn std::error::Error + Send + Sync>>(()),
                                        Err(e) => Err(Box::new(e) as Box<dyn std::error::Error + Send + Sync>),
                                    },
                                    Err(e) => Err(Box::new(e) as Box<dyn std::error::Error + Send + Sync>),
                                }
                            }
                            Err(e) => Err(Box::new(e) as Box<dyn std::error::Error + Send + Sync>),
                        },
                        Err(e) => Err(Box::new(e) as Box<dyn std::error::Error + Send + Sync>),
                    }
                };
                stream_sequence = stream_sequence.wrapping_add(1);
                if let Err(e) = result {
                    if refused_after_accept(&conn).await {
                        count_refused_after_accept(counters, &e);
                        return;
                    }
                    counters.streams_err.fetch_add(1, Ordering::Relaxed);
                    eprintln!("load-client: stream workload failed: {e}");
                }
            }
        }
    }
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
    let _ = tokio::time::timeout(CLOSE_TIMEOUT, conn.closed()).await;
}
