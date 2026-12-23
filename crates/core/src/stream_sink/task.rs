//! Native stream sink background task loop and exit guard.

use super::*;

enum PushLoopEnd {
    Wrote,
    /// Drop-newest counted the record into the gap; the stream continues.
    DroppedRecord,
    Stalled,
    Stopped,
    /// The ring refused the record as larger than any it can hold.
    Oversized,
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
) -> PushLoopEnd {
    let mut delay = std::time::Duration::from_micros(200);
    let mut stall_started: Option<std::time::Instant> = None;
    let mut heartbeat_seen = ring.consumer_heartbeat();
    loop {
        if stop.fired() {
            return PushLoopEnd::Stopped;
        }
        match ring.push(kind, timestamp_ns, stream_offset, payload) {
            PushOutcome::Written => return PushLoopEnd::Wrote,
            PushOutcome::Dropped => {
                SINK_DROPPED_RECORDS_TOTAL.fetch_add(1, Ordering::Relaxed);
                return PushLoopEnd::DroppedRecord;
            }
            PushOutcome::Oversized { .. } => return PushLoopEnd::Oversized,
            PushOutcome::WouldBlock => {
                let heartbeat = ring.consumer_heartbeat();
                let now = std::time::Instant::now();
                if heartbeat != heartbeat_seen {
                    heartbeat_seen = heartbeat;
                    stall_started = None;
                }
                let started = *stall_started.get_or_insert(now);
                if now.duration_since(started) >= backpressure_timeout {
                    return PushLoopEnd::Stalled;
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

type Terminal = (RecordType, &'static str, u32, u32);

struct Record<'a> {
    kind: RecordType,
    timestamp: u64,
    payload: &'a [u8],
}

/// Push one record and advance `offset` past it. `Some` is the terminal
/// outcome when the task must stop; `None` means keep reading.
async fn push_record(
    ring: &mut SinkRing,
    stop: &SinkStop,
    backpressure_timeout: std::time::Duration,
    counters: &SinkCounters,
    offset: &mut u64,
    record: Record<'_>,
) -> Option<Terminal> {
    let end = push_absorbing_fullness(
        ring,
        stop,
        backpressure_timeout,
        record.kind,
        record.timestamp,
        *offset,
        record.payload,
    )
    .await;
    *offset += record.payload.len() as u64;
    match end {
        PushLoopEnd::Wrote => {
            counters.records.fetch_add(1, Ordering::Relaxed);
            None
        }
        PushLoopEnd::DroppedRecord => None,
        PushLoopEnd::Stalled => Some((RecordType::Error, "E_SINK_STALLED", 0, TASK_STALLED)),
        PushLoopEnd::Stopped => Some((RecordType::Error, "E_SINK_CLOSED", 0, TASK_CLOSED)),
        PushLoopEnd::Oversized => Some((RecordType::Error, "E_SINK_INTERNAL", 0, TASK_ERROR)),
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
                    // Frames cut before a fault go out first, whatever the chunking.
                    let fault = deframer.push_bytes(&bytes, &mut frames).is_err();
                    for frame in frames.drain(..) {
                        let record = Record {
                            kind: RecordType::Message,
                            timestamp,
                            payload: &frame,
                        };
                        if let Some(done) = push_record(
                            &mut ring,
                            &stop,
                            config.backpressure_timeout,
                            &counters,
                            &mut offset,
                            record,
                        )
                        .await
                        {
                            break 'run done;
                        }
                    }
                    if fault {
                        break 'run (RecordType::Error, "E_SINK_FRAME_FAULT", 0, TASK_ERROR);
                    }
                    counters
                        .pending_partial_bytes
                        .store(deframer.pending_bytes() as u64, Ordering::Relaxed);
                } else {
                    let record = Record {
                        kind: RecordType::Data,
                        timestamp,
                        payload: &bytes,
                    };
                    if let Some(done) = push_record(
                        &mut ring,
                        &stop,
                        config.backpressure_timeout,
                        &counters,
                        &mut offset,
                        record,
                    )
                    .await
                    {
                        break 'run done;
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
                );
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
