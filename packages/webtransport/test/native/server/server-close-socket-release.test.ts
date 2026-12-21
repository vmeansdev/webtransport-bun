/**
 * `server.close()` waits, for at most a second after the server is idle, for
 * the UDP socket to close, so a caller can bind the same port as soon as it
 * resolves. The batched send path keeps a second descriptor on a flusher
 * thread, and the socket mode is resolved once per process, so each mode runs
 * in its own child. Each round leaves a client session with an open stream
 * behind, the case where the endpoint driver outlives the close.
 */

import { describe, expect, it } from "bun:test";
import { runChild } from "../../helpers/child.js";

const ROUNDS = 5;

const CHILD = `
const childWait = await import(${JSON.stringify(new URL("../../helpers/harness.ts", import.meta.url).href)});
const { createServer } = await import(${JSON.stringify(
	new URL("../../../src/index.ts", import.meta.url).href,
)});
const { connectWithRetry } = await import(${JSON.stringify(
	new URL("../../helpers/network.ts", import.meta.url).href,
)});
let port = 0;
for (let round = 0; round < ${ROUNDS}; round += 1) {
	const accepted = Promise.withResolvers();
	let server;
	try {
		server = createServer({
			port,
			tls: { certPem: "", keyPem: "" },
			onSession: (s) => accepted.resolve(s),
		});
	} catch (error) {
		console.log("round=" + round + " rebind=" + (error?.code ?? "unknown") + " port=" + port + " cause=" + error?.message);
		process.exit(0);
	}
	port = server.address.port;
	const client = await connectWithRetry("https://127.0.0.1:" + port, {
		tls: { insecureSkipVerify: true },
	});
	await childWait.withTimeout(accepted.promise, 5000, "accepted session");
	const stream = await client.createBidirectionalStream();
	stream.write(new Uint8Array([1]));
	const started = performance.now();
	await childWait.withTimeout(server.close(), 10000, "server close");
	console.log("round=" + round + " closeMs=" + Math.round(performance.now() - started));
	client.close();
}
console.log("rounds=done");
`;

async function child(env: Record<string, string | undefined>) {
	const { exitCode, stdout, stderr } = await runChild(CHILD, env, 60_000);
	const lines = stdout.split(/\r?\n/);
	const closeMs = lines.flatMap((line) => {
		const found = /closeMs=(\d+)/.exec(line);
		return found ? [Number(found[1])] : [];
	});
	return { exitCode, lines, stderr, closeMs };
}

describe("server.close() releases its UDP port", () => {
	for (const [mode, env] of [
		["one socket", { WEBTRANSPORT_NATIVE_UDP_SEND_BATCH: undefined }],
		["batched send path", { WEBTRANSPORT_NATIVE_UDP_SEND_BATCH: "8" }],
	] as const) {
		it(`lets the same port be bound again at once (${mode})`, async () => {
			const run = await child(env);
			expect(run.stderr).not.toContain("panicked");
			expect(run.exitCode).toBe(0);
			expect(run.lines.filter((l) => l.includes("rebind="))).toEqual([]);
			expect(run.lines).toContain("rounds=done");
			expect(run.closeMs).toHaveLength(ROUNDS);
			// Grace is 5 s. A close that waits for the socket stays within the
			// one-second socket limit plus the idle poll.
			for (const ms of run.closeMs) expect(ms).toBeLessThan(2500);
		}, 70_000);
	}
});
