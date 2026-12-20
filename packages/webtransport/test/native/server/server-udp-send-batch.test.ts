/**
 * Cross-connection UDP send batching. Default 0 (off: one sendmsg per
 * transmit, today's behaviour); `WEBTRANSPORT_NATIVE_UDP_SEND_BATCH=N` routes
 * every transmit through a flusher thread per socket that drains up to N per
 * sendmmsg (Linux) or one at a time (elsewhere), as a campaign-only A/B
 * override.
 *
 * The size is resolved once per process, so like the other knobs the
 * override and refusal cases each spawn their own child. The batched child
 * does a real datagram round trip in both directions so the test proves the
 * connection still works through the flusher, not merely that the getter
 * echoes the env, and it reads the batch counters back from the snapshot.
 */

import { describe, expect, it } from "bun:test";
import { runChild } from "../../helpers/child.js";

const CHILD = `
const childWait = await import(${JSON.stringify(new URL("../../helpers/harness.ts", import.meta.url).href)});
const { __TESTING__, createServer } = await import(${JSON.stringify(
	new URL("../../../src/index.ts", import.meta.url).href,
)});
const { connectWithRetry } = await import(${JSON.stringify(
	new URL("../../helpers/network.ts", import.meta.url).href,
)});
const accepted = Promise.withResolvers();
const server = createServer({
	port: 0,
	tls: { certPem: "", keyPem: "" },
	onSession: (s) => accepted.resolve(s),
});
console.log("udpSendBatch=" + __TESTING__.serverInternals(server).serverUdpSendBatch());
console.log("udpSendEagainMode=" + __TESTING__.serverInternals(server).serverUdpSendEagainMode());
console.log("reflectRingBypass=" + __TESTING__.serverInternals(server).serverReflectRingBypass());
const client = await connectWithRetry("https://127.0.0.1:" + server.address.port, {
	tls: { insecureSkipVerify: true },
});
const session = await childWait.withTimeout(accepted.promise, 5000, "accepted session");
const fromClient = session.incomingDatagrams()[Symbol.asyncIterator]();
const fromServer = client.incomingDatagrams()[Symbol.asyncIterator]();
const nextWithin = (iterator,label) => childWait.nextWithTimeout(iterator,5000,label);
await client.sendDatagram(new Uint8Array([9, 9, 9]));
const got = await nextWithin(fromClient, "client datagram");
console.log("datagram=" + Array.from(got.value ?? []).join(","));
for (let i = 0; i < 50; i += 1) await session.sendDatagram(new Uint8Array([i]));
// Datagram arrival order is unspecified. Count distinct expected payloads.
const seen = new Set();
for (let i = 0; i < 50; i += 1) {
	const back = await nextWithin(fromServer, "server datagram");
	if (back.value?.length === 1 && back.value[0] < 50) seen.add(back.value[0]);
}
console.log("downstream=" + seen.size);
const m = __TESTING__.serverInternals(server).metricsSnapshot();
console.log("batchCalls=" + (m.udpSendBatchCalls ?? -1) + " batchMessages=" + (m.udpSendBatchMessages ?? -1) + " batchFallback=" + (m.udpSendBatchFallback ?? -1) + " batchBlocked=" + (m.udpSendBatchBlocked ?? -1) + " batchDropped=" + (m.udpSendBatchDropped ?? -1) + " batchCongestionDropped=" + (m.udpSendBatchCongestionDropped ?? -1) + " batchOversized=" + (m.udpSendBatchOversized ?? -1) + " batchErrors=" + (m.udpSendBatchErrors ?? -1));
await fromClient.return?.();
await fromServer.return?.();
client.close();
await server.close();
`;

const STARTUP_REFUSAL_CHILD = `
const { __TESTING__, createServer } = await import(${JSON.stringify(
	new URL("../../../src/index.ts", import.meta.url).href,
)});
let server;
try {
	server = createServer({ port: 0, tls: { certPem: "", keyPem: "" }, onSession: () => {} });
	console.log("unexpected startup success");
} catch (error) {
	console.log("startupError=" + error.message);
	console.log("continuedAfterRefusal=true");
}
await server?.close();
`;

async function child(
	value: string | undefined,
	eagainMode?: string,
	reflectRingBypass?: string,
	source = CHILD,
) {
	const {
		exitCode: code,
		stdout,
		stderr,
	} = await runChild(
		source,
		{
			WEBTRANSPORT_NATIVE_UDP_SEND_BATCH: value,
			WEBTRANSPORT_NATIVE_UDP_SEND_EAGAIN_MODE: eagainMode,
			WEBTRANSPORT_NATIVE_REFLECT_RING_BYPASS: reflectRingBypass,
		},
		15_000,
	);
	return { code, stdout, stderr };
}

function counters(stdout: string): Record<string, number> {
	const line = stdout.split("\n").find((l) => l.startsWith("batchCalls="));
	if (!line) throw new Error(`no batch counters in ${stdout}`);
	return Object.fromEntries(
		line.split(" ").map((pair) => {
			const [key, value] = pair.split("=");
			return [key, Number(value)];
		}),
	);
}

describe("server udp send batch", () => {
	it("defaults to 0 in a process that set no override", async () => {
		const { code, stdout, stderr } = await child(undefined);
		expect(code, stderr).toBe(0);
		expect(stdout.split(/\r?\n/)).toContain("udpSendBatch=0");
		expect(stdout.split(/\r?\n/)).toContain("udpSendEagainMode=wait");
		expect(stdout.split(/\r?\n/)).toContain("reflectRingBypass=off");
	}, 20_000);

	it("resolves the reflector ring bypass and rejects malformed values", async () => {
		const accepted = await child("64", "wait", "1");
		expect(accepted.code).toBe(0);
		expect(accepted.stdout.split(/\r?\n/)).toContain("reflectRingBypass=on");

		// Malformed: one warning, then the default (off); the process lives.
		const rejected = await child("64", "wait", "true");
		expect(rejected.code).toBe(0);
		expect(rejected.stdout.split(/\r?\n/)).toContain("reflectRingBypass=off");
		expect(rejected.stderr).toContain(
			"webtransport-native: warning: WEBTRANSPORT_NATIVE_REFLECT_RING_BYPASS must be 0 or 1, got 'true'; ignoring it and using the default (0)",
		);
	}, 60_000);

	it("serves round trips in both directions through the batched socket", async () => {
		const { code, stdout, stderr } = await child("64");
		expect(code).toBe(0);
		expect(stderr).not.toContain("FATAL");
		expect(stderr).not.toContain("session accepted event dropped");
		expect(stderr).not.toContain("panicked");
		expect(stdout.split(/\r?\n/)).toContain("udpSendBatch=64");
		expect(stdout.split(/\r?\n/)).toContain("udpSendEagainMode=wait");
		expect(stdout.split(/\r?\n/)).toContain("datagram=9,9,9");
		expect(stdout.split(/\r?\n/)).toContain("downstream=50");
		const c = counters(stdout);
		// Every server transmit went through the flusher: batched on Linux,
		// one at a time elsewhere. Nothing dropped, nothing errored.
		expect(c.batchMessages).toBeGreaterThanOrEqual(0);
		expect(c.batchFallback).toBeGreaterThanOrEqual(0);
		expect((c.batchMessages ?? 0) + (c.batchFallback ?? 0)).toBeGreaterThan(0);
		expect(c.batchDropped).toBe(0);
		expect(c.batchCongestionDropped).toBe(0);
		expect(c.batchOversized).toBe(0);
		expect(c.batchErrors).toBe(0);
		if (process.platform === "linux") {
			expect(c.batchCalls).toBeGreaterThan(0);
		}
	}, 60_000);

	it("leaves the socket untouched at 0 and reports zero batch activity", async () => {
		const { code, stdout } = await child("0");
		expect(code).toBe(0);
		expect(stdout.split(/\r?\n/)).toContain("udpSendBatch=0");
		expect(stdout.split(/\r?\n/)).toContain("downstream=50");
		const c = counters(stdout);
		expect(c.batchCalls).toBe(0);
		expect(c.batchMessages).toBe(0);
		expect(c.batchFallback).toBe(0);
	}, 60_000);

	it("warns once and falls back to off on an out-of-range size", async () => {
		const { code, stdout, stderr } = await child("1");
		expect(code).toBe(0);
		expect(stdout.split(/\r?\n/)).toContain("udpSendBatch=0");
		expect(stdout.split(/\r?\n/)).toContain("downstream=50");
		expect(stderr).toContain(
			"webtransport-native: warning: WEBTRANSPORT_NATIVE_UDP_SEND_BATCH must be 0 or 2..=1024, got '1'; ignoring it and using the default (0)",
		);
		expect(stderr.split("WEBTRANSPORT_NATIVE_UDP_SEND_BATCH ").length - 1).toBe(
			1,
		);
	}, 60_000);

	it("preserves legacy drop-mode parsing with an unbatched socket", async () => {
		const accepted = await child("0", "drop");
		expect(accepted.code).toBe(0);
		expect(accepted.stdout.split(/\r?\n/)).toContain("udpSendBatch=0");
		expect(accepted.stdout.split(/\r?\n/)).toContain("udpSendEagainMode=drop");
		expect(accepted.stdout.split(/\r?\n/)).toContain("downstream=50");
		const c = counters(accepted.stdout);
		expect(c.batchCalls).toBe(0);
		expect(c.batchMessages).toBe(0);
		expect(c.batchFallback).toBe(0);
	}, 60_000);

	it("rejects batched drop mode synchronously before endpoint startup", async () => {
		const rejected = await child(
			"64",
			"drop",
			undefined,
			STARTUP_REFUSAL_CHILD,
		);
		expect(rejected.code).toBe(0);
		expect(rejected.stdout).toContain(
			"startupError=E_INTERNAL: server startup failed: WEBTRANSPORT_NATIVE_UDP_SEND_EAGAIN_MODE must be wait when WEBTRANSPORT_NATIVE_UDP_SEND_BATCH is enabled, got 'drop'",
		);
		expect(rejected.stdout.split(/\r?\n/)).toContain(
			"continuedAfterRefusal=true",
		);
		expect(rejected.stdout).not.toContain("unexpected startup success");
		expect(rejected.stderr).not.toContain("panicked");
		expect(rejected.stderr).not.toContain("E_HANDSHAKE_TIMEOUT");
	}, 20_000);

	it("warns once and falls back to wait on an unknown EAGAIN mode", async () => {
		const rejected = await child("64", "retry");
		expect(rejected.code).toBe(0);
		expect(rejected.stdout.split(/\r?\n/)).toContain("udpSendEagainMode=wait");
		expect(rejected.stdout.split(/\r?\n/)).toContain("downstream=50");
		expect(rejected.stderr).toContain(
			"webtransport-native: warning: WEBTRANSPORT_NATIVE_UDP_SEND_EAGAIN_MODE must be wait or drop, got 'retry'; ignoring it and using the default (wait)",
		);
		expect(
			rejected.stderr.split("WEBTRANSPORT_NATIVE_UDP_SEND_EAGAIN_MODE ")
				.length - 1,
		).toBe(1);
	}, 60_000);
});
