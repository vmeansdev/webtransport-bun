use super::*;
use crate::g6_protocol::G6ServerCorePlan;

fn escape_json(raw: &str) -> String {
    raw.chars()
        .flat_map(|ch| match ch {
            '"' => vec!['\\', '"'],
            '\\' => vec!['\\', '\\'],
            '\n' | '\r' | '\t' => vec![' '],
            c if (c as u32) < 0x20 => vec![' '],
            c => vec![c],
        })
        .collect()
}

pub(super) fn aggregate_connection_stats(connections: &[SessionHandle]) -> RawConnectionStats {
    let mut totals = RawConnectionStats::default();
    for handle in connections {
        let stats = handle.connection.quic_connection().stats();
        totals.datagram_frames_sent += stats.frame_tx.datagram;
        totals.datagram_frames_received += stats.frame_rx.datagram;
        totals.udp_datagrams_sent += stats.udp_tx.datagrams;
        totals.udp_datagrams_received += stats.udp_rx.datagrams;
    }
    totals
}

pub(super) fn capture_measurement_snapshot(connections: &[SessionHandle]) -> MeasurementSnapshot {
    MeasurementSnapshot {
        cpu_ms: self_cpu_ms(),
        rss_mb: self_rss_mb(),
        raw: aggregate_connection_stats(connections),
    }
}

pub(super) fn build_summary_json(
    options: &Options,
    plan: &G6ServerCorePlan,
    counters: &ServerCounters,
    raw_stats: RawConnectionStats,
    measurements: &MeasurementState,
    phase: &str,
    session_tasks: SessionTaskReport,
) -> String {
    format!(
        concat!(
            "{{",
            "\"schema\":\"g6-rust-server/1\",",
            "\"phase\":\"{}\",",
            "\"plan\":{{\"snapshotPayloadBytes\":{},\"snapshotDatagrams\":{},\"snapshotHz\":{},\"emitterSliceHz\":{},\"sliceMs\":{},\"slicesPerTick\":{}}},",
            "\"config\":{{",
            "\"port\":{},\"durationSec\":{},\"idleSec\":{},\"drainMs\":{},",
            "\"limits\":{{\"maxSessions\":{},\"maxHandshakesInFlight\":{},\"maxStreamsPerSessionBidi\":{},\"maxStreamsPerSessionUni\":{},\"maxStreamsGlobal\":{},\"maxDatagramSize\":{},\"maxQueuedBytesPerSession\":{},\"maxQueuedBytesPerStream\":{},\"idleTimeoutMs\":{}}},",
            "\"rateLimits\":{{\"handshakesPerSec\":{},\"handshakesBurst\":{},\"handshakesBurstPerPrefix\":{},\"streamsPerSec\":{},\"streamsBurst\":{},\"datagramsPerSec\":{},\"datagramsBurst\":{}}}",
            "}},",
            "\"measurements\":{{",
            "\"window\":{{\"kind\":\"steady\",\"startPhase\":\"steady\",\"endPhase\":\"drain\",\"wallMs\":{},\"synchronized\":{}}},",
            "\"serverProcessCpu\":{{\"unit\":\"cpu-ms\",\"value\":{}}},",
            "\"serverRss\":{{\"unit\":\"rss-mib\",\"value\":{}}},",
            "\"rawStages\":{{\"datagramFrameUnit\":\"quic-datagram-frames\",\"udpDatagramUnit\":\"udp-datagrams\",\"datagramFramesSent\":{},\"datagramFramesReceived\":{},\"udpDatagramsSent\":{},\"udpDatagramsReceived\":{},\"capturedBeforeTeardown\":{}}}",
            "}},",
            "\"server\":{{",
            "\"rxTotal\":{},\"rxUnstamped\":{},",
            "\"rateLimitedCount\":{},\"limitExceededCount\":{},",
            "\"rxByClass\":{{\"move\":{},\"action\":{},\"snapshot\":{},\"raid\":{},\"raidJoin\":{}}},",
            "\"emitter\":{{\"snapshotDue\":{},\"snapshotIssued\":{},\"ackDue\":{},\"ackIssued\":{},\"raidForwarded\":{},\"sendErrors\":{}}},",
            "\"rawConnectionStats\":{{\"datagramFramesSent\":{},\"datagramFramesReceived\":{},\"udpDatagramsSent\":{},\"udpDatagramsReceived\":{}}},",
            "\"sessionTasks\":{{\"joined\":{},\"panicked\":{},\"aborted\":{}}}",
            "}}",
            "}}"
        ),
        escape_json(phase),
        plan.snapshot_payload_bytes,
        plan.snapshot_datagrams,
        plan.snapshot_hz,
        plan.emitter_slice_hz,
        plan.slice_ms,
        plan.slices_per_tick,
        options.port,
        options.duration_secs,
        options.idle_secs,
        options.drain_ms,
        options.server_settings.limits.max_sessions,
        options.server_settings.limits.max_handshakes_in_flight,
        options.server_settings.limits.max_streams_per_session_bidi,
        options.server_settings.limits.max_streams_per_session_uni,
        options.server_settings.limits.max_streams_global,
        options.server_settings.limits.max_datagram_size,
        options.server_settings.limits.max_queued_bytes_per_session,
        options.server_settings.limits.max_queued_bytes_per_stream,
        options.server_settings.limits.idle_timeout_ms,
        options.server_settings.rate_limits.handshakes_per_sec,
        options.server_settings.rate_limits.handshakes_burst,
        options
            .server_settings
            .rate_limits
            .handshakes_burst_per_prefix,
        options.server_settings.rate_limits.streams_per_sec,
        options.server_settings.rate_limits.streams_burst,
        options.server_settings.rate_limits.datagrams_per_sec,
        options.server_settings.rate_limits.datagrams_burst,
        options.duration_secs * 1000,
        measurements.synchronized,
        match (
            measurements
                .steady_start
                .and_then(|snapshot| snapshot.cpu_ms),
            measurements
                .drain_start
                .and_then(|snapshot| snapshot.cpu_ms),
        ) {
            (Some(start), Some(end)) => format!("{:.3}", end - start),
            _ => "null".to_string(),
        },
        match measurements.rss_max_mb {
            Some(rss) => format!("{rss:.3}"),
            None => "null".to_string(),
        },
        measurements
            .drain_start
            .map(|snapshot| snapshot.raw.datagram_frames_sent.to_string())
            .unwrap_or_else(|| "null".to_string()),
        measurements
            .drain_start
            .map(|snapshot| snapshot.raw.datagram_frames_received.to_string())
            .unwrap_or_else(|| "null".to_string()),
        measurements
            .drain_start
            .map(|snapshot| snapshot.raw.udp_datagrams_sent.to_string())
            .unwrap_or_else(|| "null".to_string()),
        measurements
            .drain_start
            .map(|snapshot| snapshot.raw.udp_datagrams_received.to_string())
            .unwrap_or_else(|| "null".to_string()),
        measurements.drain_start.is_some(),
        counters.rx_total,
        counters.rx_unstamped,
        counters.rate_limited_count,
        counters.limit_exceeded_count,
        counters.rx_move,
        counters.rx_action,
        counters.rx_snapshot,
        counters.rx_raid,
        counters.rx_raid_join,
        counters.emitter.snapshot_due,
        counters.emitter.snapshot_issued,
        counters.emitter.ack_due,
        counters.emitter.ack_issued,
        counters.emitter.raid_forwarded,
        counters.emitter.send_errors,
        raw_stats.datagram_frames_sent,
        raw_stats.datagram_frames_received,
        raw_stats.udp_datagrams_sent,
        raw_stats.udp_datagrams_received,
        session_tasks.joined,
        session_tasks.panicked,
        session_tasks.aborted,
    )
}
