import {
	type HistogramSnapshot,
	METRICS_PREFIX,
	type MetricsSnapshot,
} from "../types/types-metrics.js";

function escapePromLabelValue(v: unknown): string {
	return String(v)
		.replace(/\\/g, "\\\\")
		.replace(/\n/g, "\\n")
		.replace(/"/g, '\\"');
}

function sanitizePromLabelName(k: string): string {
	const safe = k.replace(/[^a-zA-Z0-9_]/g, "_");
	return /^[a-zA-Z_]/.test(safe) ? safe : `_${safe}`;
}

/**
 * Convert MetricsSnapshot to Prometheus exposition format (text).
 * Gauges: sessions_active, handshakes_in_flight, streams_active, session_tasks_active, stream_tasks_active, queued_bytes_global.
 * Counters: datagrams_in, datagrams_out, datagrams_dropped, backpressure_wait_total, backpressure_timeout_total, stream_write_wait_total, stream_write_timeout_total, rate_limited_total, limit_exceeded_total.
 * When the snapshot has it: datagrams_dropped_transport_buffer (a share of datagrams_dropped).
 *
 * @example
 * ```ts
 * const snapshot = server.metricsSnapshot();
 * const text = metricsToPrometheus(snapshot, { server_id: "main" });
 * response.end(text); // Content-Type: text/plain; version=0.0.4
 * ```
 */
export function metricsToPrometheus(
	m: MetricsSnapshot,
	labels?: Record<string, string>,
): string {
	const baseLabels = labels
		? Object.entries(labels)
				.map(
					([k, v]) =>
						`${sanitizePromLabelName(k)}="${escapePromLabelValue(v)}"`,
				)
				.join(",")
		: "";
	const metricLabels = baseLabels ? `{${baseLabels}}` : "";
	const p = METRICS_PREFIX;
	const lines: string[] = [
		`# HELP ${p}sessions_active Current open sessions`,
		`# TYPE ${p}sessions_active gauge`,
		`${p}sessions_active${metricLabels} ${m.sessionsActive}`,
		`# HELP ${p}handshakes_in_flight Handshakes in progress`,
		`# TYPE ${p}handshakes_in_flight gauge`,
		`${p}handshakes_in_flight${metricLabels} ${m.handshakesInFlight}`,
		`# HELP ${p}streams_active Active streams`,
		`# TYPE ${p}streams_active gauge`,
		`${p}streams_active${metricLabels} ${m.streamsActive}`,
		`# HELP ${p}session_tasks_active Internal session tasks`,
		`# TYPE ${p}session_tasks_active gauge`,
		`${p}session_tasks_active${metricLabels} ${m.sessionTasksActive}`,
		`# HELP ${p}stream_tasks_active Internal stream tasks`,
		`# TYPE ${p}stream_tasks_active gauge`,
		`${p}stream_tasks_active${metricLabels} ${m.streamTasksActive}`,
		`# HELP ${p}queued_bytes_global Queued receive bytes plus queued stream-send bytes`,
		`# TYPE ${p}queued_bytes_global gauge`,
		`${p}queued_bytes_global${metricLabels} ${m.queuedBytesGlobal}`,
		`# HELP ${p}datagrams_in Datagrams received`,
		`# TYPE ${p}datagrams_in counter`,
		`${p}datagrams_in${metricLabels} ${m.datagramsIn}`,
		`# HELP ${p}datagrams_out Datagrams sent`,
		`# TYPE ${p}datagrams_out counter`,
		`${p}datagrams_out${metricLabels} ${m.datagramsOut}`,
		`# HELP ${p}datagrams_dropped Datagrams dropped`,
		`# TYPE ${p}datagrams_dropped counter`,
		`${p}datagrams_dropped${metricLabels} ${m.datagramsDropped}`,
		`# HELP ${p}backpressure_wait_total Datagram sends that waited for byte budget`,
		`# TYPE ${p}backpressure_wait_total counter`,
		`${p}backpressure_wait_total${metricLabels} ${m.backpressureWaitCount}`,
		`# HELP ${p}backpressure_timeout_total Datagram sends that timed out waiting for byte budget`,
		`# TYPE ${p}backpressure_timeout_total counter`,
		`${p}backpressure_timeout_total${metricLabels} ${m.backpressureTimeoutCount}`,
		`# HELP ${p}stream_write_wait_total Stream writes that had to wait to be taken, once per write`,
		`# TYPE ${p}stream_write_wait_total counter`,
		`${p}stream_write_wait_total${metricLabels} ${m.streamWriteWaitCount}`,
		`# HELP ${p}stream_write_timeout_total Stream writes that failed with E_BACKPRESSURE_TIMEOUT`,
		`# TYPE ${p}stream_write_timeout_total counter`,
		`${p}stream_write_timeout_total${metricLabels} ${m.streamWriteTimeoutCount}`,
		`# HELP ${p}rate_limited_total Handshakes, stream opens and datagrams refused by a rate limit`,
		`# TYPE ${p}rate_limited_total counter`,
		`${p}rate_limited_total${metricLabels} ${m.rateLimitedCount}`,
		`# HELP ${p}limit_exceeded_total Sessions rejected (limits)`,
		`# TYPE ${p}limit_exceeded_total counter`,
		`${p}limit_exceeded_total${metricLabels} ${m.limitExceededCount}`,
		`# HELP ${p}tls_sni_cert_selections_total Handshakes served by hostname-specific SNI certs`,
		`# TYPE ${p}tls_sni_cert_selections_total counter`,
		`${p}tls_sni_cert_selections_total${metricLabels} ${m.sniCertSelections}`,
		`# HELP ${p}tls_default_cert_selections_total Handshakes served by the default certificate`,
		`# TYPE ${p}tls_default_cert_selections_total counter`,
		`${p}tls_default_cert_selections_total${metricLabels} ${m.defaultCertSelections}`,
		`# HELP ${p}tls_unknown_sni_rejected_total Handshakes rejected because SNI did not match a configured hostname`,
		`# TYPE ${p}tls_unknown_sni_rejected_total counter`,
		`${p}tls_unknown_sni_rejected_total${metricLabels} ${m.unknownSniRejectedCount}`,
	];

	if (m.datagramsDroppedTransportBuffer !== undefined) {
		lines.push(
			`# HELP ${p}datagrams_dropped_transport_buffer Datagrams the transport evicted from a full receive buffer (also in datagrams_dropped)`,
			`# TYPE ${p}datagrams_dropped_transport_buffer counter`,
			`${p}datagrams_dropped_transport_buffer${metricLabels} ${m.datagramsDroppedTransportBuffer}`,
		);
	}
	if (m.streamsAbandoned !== undefined) {
		lines.push(
			`# HELP ${p}streams_abandoned_total Streams released by garbage collection (application stream leak)`,
			`# TYPE ${p}streams_abandoned_total counter`,
			`${p}streams_abandoned_total${metricLabels} ${m.streamsAbandoned}`,
		);
	}

	function emitHistogram(
		name: string,
		h: HistogramSnapshot | null | undefined,
	): void {
		if (!h) return;
		const raw = h as Record<string, unknown>;
		const le = (raw.le ?? []) as number[];
		const cumulativeCount = (raw.cumulativeCount ??
			raw.cumulative_count ??
			[]) as number[];
		const count = (raw.count ?? 0) as number;
		const sumSecs = (raw.sumSecs ?? raw.sum_secs ?? 0) as number;
		const bn = `${p}${name}`;
		lines.push(`# HELP ${bn}_seconds Latency histogram (seconds)`);
		lines.push(`# TYPE ${bn}_seconds histogram`);
		for (let i = 0; i < le.length; i++) {
			const v = le[i];
			const leVal =
				v === Infinity || v === undefined || v >= 1e308 ? "+Inf" : String(v);
			const bucketLabels = baseLabels
				? `{le="${leVal}",${baseLabels}}`
				: `{le="${leVal}"}`;
			lines.push(
				`${bn}_seconds_bucket${bucketLabels} ${Math.round(cumulativeCount[i] ?? 0)}`,
			);
		}
		const infBucketLabels = baseLabels
			? `{le="+Inf",${baseLabels}}`
			: `{le="+Inf"}`;
		lines.push(`${bn}_seconds_bucket${infBucketLabels} ${Math.round(count)}`);
		lines.push(`${bn}_seconds_count${metricLabels} ${Math.round(count)}`);
		lines.push(`${bn}_seconds_sum${metricLabels} ${sumSecs}`);
	}
	const mAny = m as Record<string, unknown>;
	emitHistogram(
		"handshake_latency",
		(mAny.handshakeLatency ?? mAny.handshake_latency) as
			| HistogramSnapshot
			| null
			| undefined,
	);
	emitHistogram(
		"datagram_enqueue_latency",
		(mAny.datagramEnqueueLatency ?? mAny.datagram_enqueue_latency) as
			| HistogramSnapshot
			| null
			| undefined,
	);
	emitHistogram(
		"stream_open_latency",
		(mAny.streamOpenLatency ?? mAny.stream_open_latency) as
			| HistogramSnapshot
			| null
			| undefined,
	);

	return `${lines.join("\n")}\n`;
}
