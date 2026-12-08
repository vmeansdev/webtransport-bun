//! Native stream sink background task loop and exit guard.

use super::*;

enum PushLoopEnd {
    Wrote,
    /// Drop-newest counted the record into the gap; the stream continues.
    DroppedRecord,
    Stalled,
    Stopped,
}

/// Push one record, absorbing block-mode fullness with an adaptive
/// 200µs→1ms poll of HEAD (BUDGET_POLL_INTERVAL precedent). Fullness is
/// consumer-bound latency already; the poll costs nothing when there is room.
async fn push_absorbing_fullness(
    ring: &mut SinkRing,
    stop: &SinkStop,
    backpressure_timeout: std::time::Duration,
    kind: RecordType,
    timestamp_ns: u64,
    stream_offset: u64,
    payload: &[u8],
) -> std::result::Result<PushLoopEnd, String> {
    let mut delay = std::time::Duration::from_micros(200);
    let mut stall_started: Option<std::time::Instant> = None;
    let mut heartbeat_seen = ring.consumer_heartbeat();
    loop {
        if stop.fired() {
            return Ok(PushLoopEnd::Stopped);
        }
        match ring.push(kind, timestamp_ns, stream_offset, payload)? {
            PushOutcome::Written => return Ok(PushLoopEnd::Wrote),
            PushOutcome::Dropped => {
                SINK_DROPPED_RECORDS_TOTAL.fetch_add(1, Ordering::Relaxed);
                return Ok(PushLoopEnd::DroppedRecord);
            }
            PushOutcome::WouldBlock => {
                let heartbeat = ring.consumer_heartbeat();
                let now = std::time::Instant::now();
                if heartbeat != heartbeat_seen {
                    heartbeat_seen = heartbeat;
                    stall_started = None;
                }
                let started = *stall_started.get_or_insert(now);
                if now.duration_since(started) >= backpressure_timeout {
                    return Ok(PushLoopEnd::Stalled);
                }
                tokio::select! {
                    _ = tokio::time::sleep(delay) => {}
                    _ = stop.notify.notified() => {}
                }
                delay = (delay * 2).min(std::time::Duration::from_millis(1));
            }
        }
    }
}

/// The sink task: the read loop that replaces JS consumption for one stream.
/// Owns the transport stream and the ring writer; owns no napi values, which
/// makes the Bun rejected-async self-ref leak class structurally impossible
/// here. `retain` is dropped on exit (stream guard, sink slot, and whatever
/// else must live exactly as long as the task).
///
/// `exit` fires `exited` and runs its callback exactly once when the task is
/// finished with the ring, on every way out: normal return, panic, or the
/// future being dropped (abort, runtime shutdown). It runs after `exited` fires and after the
/// body (the only code that touches the ring) is gone, so a callback that
/// releases the ring's backing memory can never race a write.
pub async fn run_sink_task<R, F>(
    source: SinkSource,
    ring: SinkRing,
    config: SinkTaskConfig,
    counters: std::sync::Arc<SinkCounters>,
    stop: std::sync::Arc<SinkStop>,
    exit: SinkExitGuard<F>,
    retain: R,
) where
    R: Send + 'static,
    F: FnOnce() + Send + 'static,
{
    // A parameter, so it drops after the body future below: the ring and
    // `retain` (owned by the body) are gone by the time it fires. It also
    // fires if this future is dropped without ever being polled.
    let _exit = exit;
    sink_task_body(source, ring, config, counters, stop, retain).await;
}

/// Fires the `exited` signal, then runs the exit callback once, when dropped.
pub struct SinkExitGuard<F: FnOnce()> {
    exited: std::sync::Arc<SinkStop>,
    on_exit: Option<F>,
}

impl<F: FnOnce()> SinkExitGuard<F> {
    pub fn new(exited: std::sync::Arc<SinkStop>, on_exit: F) -> Self {
        Self {
            exited,
            on_exit: Some(on_exit),
        }
    }
}

impl<F: FnOnce()> Drop for SinkExitGuard<F> {
    fn drop(&mut self) {
        self.exited.fire();
        if let Some(on_exit) = self.on_exit.take() {
            on_exit();
        }
    }
}

async fn sink_task_body<R: Send + 'static>(
    mut source: SinkSource,
    mut ring: SinkRing,
    config: SinkTaskConfig,
    counters: std::sync::Arc<SinkCounters>,
    stop: std::sync::Arc<SinkStop>,
    retain: R,
) {
    let mut deframer = config.framing;
    let mut offset = config.base_offset;
    let read_cap = max_payload_bytes(ring.data_capacity).min(64 * 1024);
    let mut frames: Vec<bytes::Bytes> = Vec::new();
    // Drop-newest liveness: (heartbeat value, when it last changed). Only
    // consulted when `idle_timeout` is configured; a merely idle consumer on
    // an idle wire is never killed (no chunks, no checks, nothing lost).
    let mut idle_watch: Option<(u32, std::time::Instant)> = None;

    // (terminal kind, code payload, aux, final task state)
    let outcome: (RecordType, &'static str, u32, u32) = 'run: loop {
        // Register for the stop wake-up before checking the flag: a stop
        // fired earlier is caught by the check, one fired later by the
        // registered `Notified`; none can fall between the two.
        let stopped = stop.notify.notified();
        tokio::pin!(stopped);
        stopped.as_mut().enable();
        if stop.fired() {
            break 'run (RecordType::Error, "E_SINK_CLOSED", 0, TASK_CLOSED);
        }
        let chunk = tokio::select! {
            chunk = source.read(read_cap) => chunk,
            _ = &mut stopped => break 'run (RecordType::Error, "E_SINK_CLOSED", 0, TASK_CLOSED),
        };
        if stop.fired() {
            break 'run (RecordType::Error, "E_SINK_CLOSED", 0, TASK_CLOSED);
        }
        match chunk {
            Ok(Some(bytes)) => {
                let timestamp = clock_now_ns(config.clock);
                counters
                    .bytes_in
                    .fetch_add(bytes.len() as u64, Ordering::Relaxed);
                if let Some(ref mut deframer) = deframer {
                    frames.clear();
                    if deframer.push_bytes(&bytes, &mut frames).is_err() {
                        break 'run (RecordType::Error, "E_SINK_FRAME_FAULT", 0, TASK_ERROR);
                    }
                    for frame in frames.drain(..) {
                        let end = push_absorbing_fullness(
                            &mut ring,
                            &stop,
                            config.backpressure_timeout,
                            RecordType::Message,
                            timestamp,
                            offset,
                            &frame,
                        )
                        .await;
                        offset += frame.len() as u64;
                        match end {
                            Ok(PushLoopEnd::Wrote) => {
                                counters.records.fetch_add(1, Ordering::Relaxed);
                            }
                            Ok(PushLoopEnd::DroppedRecord) => {}
                            Ok(PushLoopEnd::Stalled) => {
                                break 'run (RecordType::Error, "E_SINK_STALLED", 0, TASK_STALLED)
                            }
                            Ok(PushLoopEnd::Stopped) => {
                                break 'run (RecordType::Error, "E_SINK_CLOSED", 0, TASK_CLOSED)
                            }
                            Err(_) => {
                                break 'run (RecordType::Error, "E_SINK_INTERNAL", 0, TASK_ERROR)
                            }
                        }
                    }
                    counters
                        .pending_partial_bytes
                        .store(deframer.pending_bytes() as u64, Ordering::Relaxed);
                } else {
                    let len = bytes.len() as u64;
                    let end = push_absorbing_fullness(
                        &mut ring,
                        &stop,
                        config.backpressure_timeout,
                        RecordType::Data,
                        timestamp,
                        offset,
                        &bytes,
                    )
                    .await;
                    offset += len;
                    match end {
                        Ok(PushLoopEnd::Wrote) => {
                            counters.records.fetch_add(1, Ordering::Relaxed);
                        }
                        Ok(PushLoopEnd::DroppedRecord) => {}
                        Ok(PushLoopEnd::Stalled) => {
                            break 'run (RecordType::Error, "E_SINK_STALLED", 0, TASK_STALLED)
                        }
                        Ok(PushLoopEnd::Stopped) => {
                            break 'run (RecordType::Error, "E_SINK_CLOSED", 0, TASK_CLOSED)
                        }
                        Err(_) => break 'run (RecordType::Error, "E_SINK_INTERNAL", 0, TASK_ERROR),
                    }
                }
                // Drop-newest liveness (block mode has the fullness loop's
                // deadline instead): heartbeat frozen across `idle_timeout`
                // of arriving data means the consumer is gone.
                if let Some(idle) = config.idle_timeout {
                    let heartbeat = ring.consumer_heartbeat();
                    let now = std::time::Instant::now();
                    match idle_watch {
                        Some((seen, since)) if seen == heartbeat => {
                            if now.duration_since(since) >= idle {
                                break 'run (RecordType::Error, "E_SINK_STALLED", 0, TASK_STALLED);
                            }
                        }
                        _ => idle_watch = Some((heartbeat, now)),
                    }
                }
            }
            Ok(None) => break 'run (RecordType::Eof, "", 0, TASK_EOF),
            Err(wire) => {
                break 'run (
                    wire.kind,
                    wire.code,
                    wire.aux,
                    if wire.kind == RecordType::Reset {
                        TASK_RESET
                    } else {
                        TASK_ERROR
                    },
                )
            }
        }
    };

    let (kind, code, aux, task_state) = outcome;
    if task_state == TASK_STALLED || task_state == TASK_CLOSED {
        source.stop(0);
    } else {
        drop(source);
    }
    let payload = &code.as_bytes()[..code.len().min(MAX_TERMINAL_PAYLOAD_BYTES)];
    let terminal_payload = if kind == RecordType::Error {
        payload
    } else {
        &[]
    };
    ring.push_terminal(
        kind,
        clock_now_ns(config.clock),
        offset,
        terminal_payload,
        aux,
    );
    ring.set_exited();
    counters.task_state.store(task_state, Ordering::Release);
    drop(retain);
}

// ---------------------------------------------------------------------------
// napi option/result shapes (consumed by the handle methods in client_stream)
// ---------------------------------------------------------------------------
