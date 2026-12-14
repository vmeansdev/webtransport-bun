/**
 * Server-side ACK cadence requested of the client. Default `default`
 * (today's behaviour, quinn's stock cadence); `WEBTRANSPORT_NATIVE_ACK_CADENCE=relaxed`
 * widens `max_ack_delay` to 100 ms and requests ACK_FREQUENCY (threshold 10,
 * 100 ms), as a campaign-only A/B override.
 *
 * The mode is resolved once per process, so like the recv-runtime knob the
 * override and refusal cases each spawn their own child. The relaxed child
 * sends a datagram from client to server so the test proves the connection still
 * works under the relaxed cadence, not merely that the getter echoes the env.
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
console.log("ackCadence=" + __TESTING__.serverInternals(server).serverAckCadence());
const client = await connectWithRetry("https://127.0.0.1:" + server.address.port, {
	tls: { insecureSkipVerify: true },
});
const session = await childWait.withTimeout(accepted.promise, 5000, "accepted session");
const fromClient = session.incomingDatagrams()[Symbol.asyncIterator]();
await client.sendDatagram(new Uint8Array([9, 9, 9]));
const got = await childWait.nextWithTimeout(fromClient, 30000, "child pull");
console.log("datagram=" + Array.from(got.value ?? []).join(","));
await fromClient.return?.();
client.close();
await server.close();
`;

async function child(value: string | undefined) {
	const {
		exitCode: code,
		stdout,
		stderr,
	} = await runChild(CHILD, { WEBTRANSPORT_NATIVE_ACK_CADENCE: value }, 50000);
	return { code, stdout, stderr };
}

describe("server ack cadence", () => {
	it("defaults to default in a process that set no override", async () => {
		const { code, stdout } = await child(undefined);
		expect(code).toBe(0);
		expect(stdout.split(/\r?\n/)).toContain("ackCadence=default");
	}, 60000);

	it("receives a datagram under the relaxed cadence", async () => {
		const { code, stdout, stderr } = await child("relaxed");
		expect(code).toBe(0);
		expect(stderr).not.toContain("FATAL");
		expect(stderr).not.toContain("panicked");
		expect(stderr).not.toContain(
			"connect registry insert client handle registry mutex was poisoned",
		);
		expect(stdout.split(/\r?\n/)).toContain("ackCadence=relaxed");
		expect(stdout.split(/\r?\n/)).toContain("datagram=9,9,9");
	}, 60_000);

	it("receives the same datagram in default mode", async () => {
		const { code, stdout } = await child("default");
		expect(code).toBe(0);
		expect(stdout.split(/\r?\n/)).toContain("ackCadence=default");
		expect(stdout.split(/\r?\n/)).toContain("datagram=9,9,9");
	}, 60_000);

	it("warns once and falls back to the default on an unknown mode", async () => {
		const { code, stdout, stderr } = await child("both");
		expect(code).toBe(0);
		expect(stdout.split(/\r?\n/)).toContain("ackCadence=default");
		expect(stdout.split(/\r?\n/)).toContain("datagram=9,9,9");
		expect(stderr).toContain(
			"webtransport-native: warning: WEBTRANSPORT_NATIVE_ACK_CADENCE must be 'default' or 'relaxed', got 'both'; ignoring it and using the default (default)",
		);
		expect(stderr.split("WEBTRANSPORT_NATIVE_ACK_CADENCE").length - 1).toBe(1);
	}, 60_000);
});
