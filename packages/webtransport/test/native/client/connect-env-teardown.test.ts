/**
 * A worker torn down with a native session open: whether it took the session
 * or was torn down between the established connect and its callback, the
 * addon closes the session with the worker's environment instead of keeping
 * it, and its connection, for the life of the process. The teardown is an
 * expected one, so nothing is printed to the application's stderr.
 */
import { describe, expect, it } from "bun:test";
import { fileURLToPath } from "node:url";
import { createServer, type ServerSession } from "../../../src/index.js";
import { generateCertForNames } from "../../helpers/certs.js";
import { sleep, waitFor, withTimeout } from "../../helpers/harness.js";

import { terminateConnectWorker } from "../../helpers/terminate-connect-worker.js";

async function withBlockedConnectWorker(
	take: boolean,
	run: (
		held: boolean,
		terminate: () => void,
		session: () => Promise<ServerSession>,
	) => Promise<void>,
): Promise<void> {
	const cert = generateCertForNames(["localhost", "127.0.0.1"]);
	if (!cert) throw new Error("certificate generation failed");
	const sessions: ServerSession[] = [];
	const server = createServer({
		host: "127.0.0.1",
		port: 0,
		tls: { certPem: cert.certPem, keyPem: cert.keyPem },
		onSession: (s) => {
			sessions.push(s);
		},
	});
	const worker = new Worker(
		new URL("../../helpers/blocked-connect-worker.ts", import.meta.url).href,
	);
	const gate = new Int32Array(new SharedArrayBuffer(4));
	const terminate = () => terminateConnectWorker(worker, gate);
	try {
		const blocking = new Promise<boolean>((resolve) =>
			worker.addEventListener("message", (e) => resolve(e.data.held), {
				once: true,
			}),
		);
		worker.postMessage({ port: server.address.port, take, gate: gate.buffer });
		const held = await withTimeout(blocking, 8000, "the worker blocks");
		await run(held, terminate, async () => {
			await waitFor(
				() => sessions.length,
				(n) => n === 1,
				8000,
				5,
				"server session",
			);
			const [session] = sessions;
			if (!session) throw new Error("no server session");
			return session;
		});
	} finally {
		terminate();
		await withTimeout(server.close(), 5000, "server close");
		cert.cleanup();
	}
}

function stillLive(session: ServerSession) {
	return Promise.race([
		session.closed.then(() => false),
		sleep(5).then(() => true),
	]);
}
describe("a native session whose worker is torn down", () => {
	it("closes when the worker never took it", async () => {
		await withBlockedConnectWorker(
			false,
			async (held, terminate, serverSession) => {
				const session = await serverSession();
				// Gives the client time to register the established session, so
				// the teardown hook is what closes it; the order is not assumed.
				await sleep(100);
				expect(held, "untaken control requires a blocked connect").toBe(false);
				expect(
					await stillLive(session),
					"server session must still be active before teardown",
				).toBe(true);
				terminate();
				const info = await withTimeout(
					session.closed,
					3000,
					"the untaken session closes",
				);
				// Whether the teardown hook or the undeliverable connect callback
				// closes it, the close is quiet: no E_INTERNAL reason for the peer.
				expect(info).toEqual({ code: 0, reason: "" });
			},
		);
	}, 20_000);

	it("closes when the worker took it and still holds it", async () => {
		await withBlockedConnectWorker(
			true,
			async (held, terminate, serverSession) => {
				const session = await serverSession();
				expect(held, "held control requires an established client").toBe(true);
				expect(
					await stillLive(session),
					"held client must still be live before teardown",
				).toBe(true);
				terminate();
				const info = await withTimeout(
					session.closed,
					3000,
					"the held session closes",
				);
				expect(info).toEqual({ code: 0, reason: "" });
			},
		);
	}, 20_000);

	it("prints nothing to stderr for the teardown", async () => {
		const child = Bun.spawn(
			[
				process.execPath,
				fileURLToPath(
					new URL("../../helpers/worker-teardown-child.ts", import.meta.url),
				),
			],
			{
				stdout: "pipe",
				stderr: "pipe",
				env: {
					...process.env,
					WEBTRANSPORT_SUPPRESS_INSECURE_SKIP_VERIFY_WARN: "0",
				},
			},
		);
		const [exited, stdout, stderr] = await withTimeout(
			Promise.all([
				child.exited,
				new Response(child.stdout).text(),
				new Response(child.stderr).text(),
			]),
			30000,
			"child exits with both pipes",
		).catch(async (error) => {
			child.kill("SIGKILL");
			await withTimeout(child.exited, 2000, "child reaped");
			throw error;
		});
		expect({ exited, stdout }).toEqual({
			exited: 0,
			stdout: [true, false]
				.map(
					(held) =>
						JSON.stringify({ held, info: { code: 0, reason: "" } }) + "\n",
				)
				.join(""),
		});
		// Certificate generation precedes worker setup and may emit OpenSSL
		// progress. During each teardown only the dev TLS warning is expected.
		const lines = stderr.split(/\r?\n/);
		const warning =
			"[webtransport] warn: tls.insecureSkipVerify is enabled — dev only, never use in production";
		const start = lines.indexOf("worker setup complete");
		expect(start).toBeGreaterThanOrEqual(0);
		expect(
			lines.slice(start + 1).filter(Boolean),
			"no unexpected child diagnostics before TLS warning",
		).toEqual([warning, warning]);
	}, 40_000);
});
