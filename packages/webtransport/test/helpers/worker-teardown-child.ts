/**
 * Child process for the worker-teardown stderr test: tears down workers that
 * hold (or never took) a native session, once each, and exits 0 when every
 * server session closed. Its stderr is what the test inspects.
 */
import { createServer, type ServerSession } from "../../src/index.js";
import { generateCertForNames } from "./certs.js";
import { sleep, waitFor, withTimeout } from "./harness.js";

import { terminateConnectWorker } from "./terminate-connect-worker.js";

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
try {
	process.stderr.write("worker setup complete\n");
	for (const take of [true, false]) {
		const before = sessions.length;
		const worker = new Worker(
			new URL("./blocked-connect-worker.ts", import.meta.url).href,
		);
		const blocking = new Promise<boolean>((resolve) =>
			worker.addEventListener("message", (e) => resolve(e.data.held), {
				once: true,
			}),
		);
		const gate = new Int32Array(new SharedArrayBuffer(4));
		worker.postMessage({ port: server.address.port, take, gate: gate.buffer });
		try {
			const held = await withTimeout(blocking, 8000, "worker ready");
			if (held !== take) throw new Error("worker held unexpected session");
			await waitFor(
				() => sessions.length,
				(count) => count === before + 1,
				8000,
				5,
				"server session",
			);
			const session = sessions[before] as ServerSession;
			if (!take) await sleep(100);
			if (server.metricsSnapshot().sessionsActive !== 1)
				throw new Error("session ended before worker termination");
			terminateConnectWorker(worker, gate);
			const info = await withTimeout(session.closed, 5000, "session closes");
			process.stdout.write(`${JSON.stringify({ held, info })}\n`);
		} finally {
			terminateConnectWorker(worker, gate);
		}
	}
} finally {
	await withTimeout(server.close(), 5000, "server close");
	cert.cleanup();
}
