// The TypeScript and Rust formatters must print the same bytes. TypeScript
// keeps its own because metricsToPrometheus() also renders WASM snapshots on
// hosts that have no native addon.
import { expect, test } from "bun:test";
import { resolve } from "node:path";
import {
	__TESTING__,
	type connect,
	createServer,
	METRICS_PREFIX,
	metricsToPrometheus,
} from "../../../src/index.js";
import { getNativeOrThrow } from "../../../src/native/addon.js";
import type { InternalMetricsSnapshot } from "../../../src/native/server/server-internals.js";
import { withTimeout } from "../../helpers/harness.js";
import { connectWithRetry } from "../../helpers/tls-setup.js";

type RustFormatter = {
	prometheusTextForTests(
		snapshot: InternalMetricsSnapshot,
		prefix: string,
		labelNames: string[],
		labelValues: string[],
	): string;
};

function expectSameText(
	snapshot: InternalMetricsSnapshot,
	labels?: Record<string, string>,
): string {
	const { prometheusTextForTests: render } =
		getNativeOrThrow() as unknown as RustFormatter;
	const text = metricsToPrometheus(snapshot, labels);
	expect(
		render(
			snapshot,
			METRICS_PREFIX,
			Object.keys(labels ?? {}),
			Object.values(labels ?? {}),
		),
	).toBe(text);
	return text;
}

const LABELS: (Record<string, string> | undefined)[] = [
	undefined,
	{},
	{ server_id: "main" },
	{ zone: "b", "server-id": "a", "9x": "c", "": "d", "é😀": "e" },
	{ path: 'C:\\n "x"\n\r\té😀\u0000' },
	{ 2: "integer keys come first", 1: "", camelCase: "a,b={}" },
];

function liveServer(onSession: () => void = () => {}) {
	return createServer({
		port: 0,
		tls: { certPem: "", keyPem: "" },
		onSession,
	});
}

function nativeSnapshot(server: ReturnType<typeof liveServer>) {
	const internals = __TESTING__.serverInternals(server);
	if (!internals) throw Error("no server internals");
	return internals.metricsSnapshot();
}

test("real snapshots render the same before and after traffic", async () => {
	const accepted = Promise.withResolvers<void>();
	const server = liveServer(() => accepted.resolve());
	let client: Awaited<ReturnType<typeof connect>> | undefined;
	try {
		for (const labels of LABELS) expectSameText(nativeSnapshot(server), labels);
		client = await connectWithRetry(
			`https://127.0.0.1:${server.address.port}`,
			{ tls: { insecureSkipVerify: true } },
		);
		await withTimeout(accepted.promise, 5000, "session accepted");
		await client.sendDatagram(new Uint8Array(8));
		const snapshot = nativeSnapshot(server);
		expect(snapshot.handshakeLatency?.count).toBe(1);
		for (const labels of LABELS) {
			const text = expectSameText(snapshot, labels);
			expect(text).toContain("handshake_latency_seconds_sum");
		}
		expectSameText(JSON.parse(JSON.stringify(snapshot)));
	} finally {
		client?.close();
		await server.close();
	}
}, 20_000);

test("synthetic values render the same at every magnitude", async () => {
	const server = liveServer();
	const base = nativeSnapshot(server);
	await server.close();
	// mulberry32, so a failure repeats.
	let state = 0x5eed;
	const random = () => {
		state = (state + 0x6d2b79f5) | 0;
		let t = Math.imul(state ^ (state >>> 15), 1 | state);
		t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t;
		return ((t ^ (t >>> 14)) >>> 0) / 2 ** 32;
	};
	const u32 = () => Math.floor(random() * 2 ** (random() * 32));
	const u64 = () => Math.floor(random() * 2 ** (random() * 63.9));
	const bits = new DataView(new ArrayBuffer(8));
	const anyDouble = () => {
		bits.setUint32(0, random() * 2 ** 32);
		bits.setUint32(4, random() * 2 ** 32);
		return bits.getFloat64(0);
	};
	const edges = [
		0,
		-0,
		1e-6,
		9.5e-7,
		1e-7,
		0.1 + 0.2,
		2 ** 53,
		1e20,
		1e21,
		999999999999999900000,
		5e-324,
		Number.MAX_VALUE,
		1e308,
		Number.NaN,
		Number.POSITIVE_INFINITY,
		Number.NEGATIVE_INFINITY,
	];
	const histogram = (round: number) => {
		const le = [
			edges[round % edges.length] ?? 0,
			random() * 10,
			random() * 10 ** (random() * 30 - 10),
			anyDouble(),
			// Quarters at this size fall halfway between two shortest forms.
			2 ** 50 + Math.floor(random() * 2 ** 50) + 0.25,
			2 ** 50 + Math.floor(random() * 2 ** 50) + 0.75,
		];
		return {
			le,
			// Shorter than `le` on purpose: a missing count prints as 0.
			cumulativeCount: le.slice(round % 4).map(u64),
			count: u64(),
			sumSecs: edges[(round >> 1) % edges.length] ?? 0,
		};
	};
	for (let round = 0; round < 2000; round++) {
		const snapshot: InternalMetricsSnapshot = {
			...base,
			sessionsActive: u32(),
			handshakesInFlight: u32(),
			streamsActive: u32(),
			sessionTasksActive: u32(),
			streamTasksActive: u32(),
			queuedBytesGlobal: u64(),
			datagramsIn: u64(),
			datagramsOut: u64(),
			datagramsDropped: u64(),
			backpressureWaitCount: u64(),
			backpressureTimeoutCount: u64(),
			streamWriteWaitCount: u64(),
			streamWriteTimeoutCount: u64(),
			rateLimitedCount: u64(),
			limitExceededCount: u64(),
			sniCertSelections: u64(),
			defaultCertSelections: u64(),
			unknownSniRejectedCount: u64(),
			datagramsDroppedTransportBuffer: u64(),
			streamsAbandoned: u64(),
			handshakeLatency: histogram(round),
			datagramEnqueueLatency: { ...histogram(round + 1), sumSecs: anyDouble() },
			streamOpenLatency: { ...histogram(round + 2), sumSecs: random() * 100 },
		};
		expectSameText(snapshot, LABELS[round % LABELS.length]);
	}
}, 20_000);

test("a snapshot renders on a host without the native addon", () => {
	const entry = new URL("../../../src/index.ts", import.meta.url).href;
	const child = Bun.spawnSync(
		[
			process.execPath,
			"-e",
			`const { metricsToPrometheus, createServer } = await import(${JSON.stringify(entry)});
			try { createServer({ port: 0, tls: { certPem: "", keyPem: "" }, onSession() {} }); }
			catch { console.log("no addon"); }
			console.log(metricsToPrometheus({ sessionsActive: 3 }, { site: "a" }).split("\\n")[2]);`,
		],
		{
			env: {
				...process.env,
				WEBTRANSPORT_NATIVE_ADDON_PATH: resolve(
					import.meta.dir,
					"absent-addon.node",
				),
			},
			timeout: 10_000,
		},
	);
	expect(child.stdout.toString().trim().split("\n")).toEqual([
		"no addon",
		'webtransport_sessions_active{site="a"} 3',
	]);
	expect(child.exitCode).toBe(0);
}, 20_000);
