import { describe, expect, it } from "bun:test";
import { readFileSync } from "node:fs";
import { join } from "node:path";
import {
	type MetricsSnapshot,
	metricsToPrometheus,
} from "../../../src/index.js";

const snapshot = {
	sessionsActive: 0,
	handshakesInFlight: 0,
	streamsActive: 0,
	sessionTasksActive: 0,
	streamTasksActive: 0,
	queuedBytesGlobal: 0,
	datagramsIn: 0,
	datagramsOut: 0,
	datagramsDropped: 0,
	backpressureWaitCount: 0,
	backpressureTimeoutCount: 0,
	rateLimitedCount: 0,
	limitExceededCount: 0,
} as unknown as MetricsSnapshot;

function sessionsActiveLine(labels: Record<string, string>): string {
	const line = metricsToPrometheus(snapshot, labels)
		.split("\n")
		.find((l) => l.startsWith("webtransport_sessions_active{"));
	if (!line) throw new Error("no sessions_active series");
	return line;
}

describe("metricsToPrometheus label names", () => {
	it("keeps valid names as given and rewrites invalid ones as METRICS.md says", () => {
		expect(
			sessionsActiveLine({ camelCase: "a", "server-id": "b", "9x": "c" }),
		).toBe(
			'webtransport_sessions_active{camelCase="a",server_id="b",_9x="c"} 0',
		);
		const metricsDoc = readFileSync(
			join(import.meta.dir, "..", "..", "..", "..", "..", "docs", "METRICS.md"),
			"utf8",
		).replace(/\s+/g, " ");
		expect(metricsDoc).not.toContain(
			"Label names are emitted exactly as given",
		);
		expect(metricsDoc).toContain(
			"every character outside `[A-Za-z0-9_]` becomes `_`, and a name that then starts with a digit gets a leading `_`",
		);
	});
});

describe("metricsToPrometheus stream write counters", () => {
	it("emits the stream write waits and timeouts as counters", () => {
		const text = metricsToPrometheus({
			...snapshot,
			streamWriteWaitCount: 7,
			streamWriteTimeoutCount: 2,
		});
		const lines = text.split("\n");
		expect(lines).toContain(
			"# TYPE webtransport_stream_write_wait_total counter",
		);
		expect(lines).toContain("webtransport_stream_write_wait_total 7");
		expect(lines).toContain(
			"# TYPE webtransport_stream_write_timeout_total counter",
		);
		expect(lines).toContain("webtransport_stream_write_timeout_total 2");
	});
});

it("omits unavailable transport drop and abandonment counters and preserves explicit zero", () => {
	const absent = metricsToPrometheus(snapshot);
	expect(absent).not.toContain(
		"webtransport_datagrams_dropped_transport_buffer",
	);
	expect(absent).not.toContain("webtransport_streams_abandoned_total");
	for (const [drops, abandoned] of [
		[0, 13],
		[17, 0],
	] as const) {
		const lines = metricsToPrometheus(
			{
				...snapshot,
				datagramsDroppedTransportBuffer: drops,
				streamsAbandoned: abandoned,
			},
			{ site: "local" },
		).split("\n");
		expect(lines).toContain(
			`webtransport_datagrams_dropped_transport_buffer{site="local"} ${drops}`,
		);
		expect(lines).toContain(
			`webtransport_streams_abandoned_total{site="local"} ${abandoned}`,
		);
	}
});

it("retains cumulative Rust histogram counts and applies labels to every sample", () => {
	const legacy = {
		...snapshot,
		handshake_latency: {
			le: [0.001, 0.005],
			cumulative_count: [1, 3],
			count: 4,
			sum_secs: 0.021,
		},
	};
	const samples = metricsToPrometheus(legacy, { "node-id": 'a"b' })
		.split("\n")
		.filter((line) =>
			line.startsWith("webtransport_handshake_latency_seconds_"),
		);
	expect(samples).toEqual([
		'webtransport_handshake_latency_seconds_bucket{le="0.001",node_id="a\\"b"} 1',
		'webtransport_handshake_latency_seconds_bucket{le="0.005",node_id="a\\"b"} 3',
		'webtransport_handshake_latency_seconds_bucket{le="+Inf",node_id="a\\"b"} 4',
		'webtransport_handshake_latency_seconds_count{node_id="a\\"b"} 4',
		'webtransport_handshake_latency_seconds_sum{node_id="a\\"b"} 0.021',
	]);
});

it("preserves cumulative buckets and appends the single total with optional labels", () => {
	for (const labels of [undefined, { lane: "test" }]) {
		const text = metricsToPrometheus(
			{
				...snapshot,
				handshakeLatency: {
					le: [0.5, 1],
					cumulativeCount: [2, 3],
					count: 4,
					sumSecs: 2.5,
				},
			} as MetricsSnapshot,
			labels,
		);
		const prefix = "webtransport_handshake_latency_seconds_bucket";
		const tag = labels ? ',lane="test"' : "";
		expect(text.split("\n").filter((line) => line.startsWith(prefix))).toEqual([
			`${prefix}{le="0.5"${tag}} 2`,
			`${prefix}{le="1"${tag}} 3`,
			`${prefix}{le="+Inf"${tag}} 4`,
		]);
	}
});
