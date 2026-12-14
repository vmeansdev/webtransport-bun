/**
 * Placement of quinn's endpoint driver. Default `shared` (today's behaviour);
 * `WEBTRANSPORT_NATIVE_SERVER_RECV_RUNTIME=dedicated` moves the socket reader
 * to its own thread, as a campaign-only A/B override.
 *
 * The mode is resolved once per process, so like the worker-count knob the
 * override and refusal cases each spawn their own child. The dedicated child
 * sends a datagram from client to server so the test proves the reader works when it
 * lives on the dedicated thread, not merely that the getter echoes the env.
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
console.log("recv=" + __TESTING__.serverInternals(server).serverRecvRuntime());
const client = await connectWithRetry("https://127.0.0.1:" + server.address.port, {
	tls: { insecureSkipVerify: true },
});
const session = await childWait.withTimeout(accepted.promise, 5000, "accepted session");
const fromClient = session.incomingDatagrams()[Symbol.asyncIterator]();
await client.sendDatagram(new Uint8Array([7, 7, 7]));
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
	} = await runChild(
		CHILD,
		{ WEBTRANSPORT_NATIVE_SERVER_RECV_RUNTIME: value },
		50000,
	);
	return { code, stdout, stderr };
}

describe("server receive runtime", () => {
	it("defaults to shared in a process that set no override", async () => {
		const { code, stdout } = await child(undefined);
		expect(code).toBe(0);
		expect(stdout.split(/\r?\n/)).toContain("recv=shared");
	}, 60000);

	it("receives a datagram with the reader on a dedicated thread", async () => {
		const { code, stdout, stderr } = await child("dedicated");
		expect(code).toBe(0);
		expect(stderr).not.toContain("FATAL");
		expect(stderr).not.toContain("panicked");
		expect(stdout.split(/\r?\n/)).toContain("recv=dedicated");
		expect(stdout.split(/\r?\n/)).toContain("datagram=7,7,7");
	}, 60_000);

	it("receives the same datagram in shared mode", async () => {
		const { code, stdout } = await child("shared");
		expect(code).toBe(0);
		expect(stdout.split(/\r?\n/)).toContain("recv=shared");
		expect(stdout.split(/\r?\n/)).toContain("datagram=7,7,7");
	}, 60_000);

	it("warns once and falls back to shared on an unknown mode", async () => {
		const { code, stdout, stderr } = await child("both");
		expect(code).toBe(0);
		expect(stdout.split(/\r?\n/)).toContain("recv=shared");
		expect(stdout.split(/\r?\n/)).toContain("datagram=7,7,7");
		expect(stderr).toContain(
			"webtransport-native: warning: WEBTRANSPORT_NATIVE_SERVER_RECV_RUNTIME must be 'shared' or 'dedicated', got 'both'; ignoring it and using the default (shared)",
		);
		expect(
			stderr.split("WEBTRANSPORT_NATIVE_SERVER_RECV_RUNTIME").length - 1,
		).toBe(1);
	}, 60_000);
});
