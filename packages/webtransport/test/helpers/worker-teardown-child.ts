/**
 * Child process for the worker-teardown stderr test: tears down workers that
 * hold (or never took) a native session, once each, and exits 0 when every
 * server session closed. Its stderr is what the test inspects.
 */
import { createServer, type ServerSession } from "../../src/index.js";
import { generateCertForNames } from "./certs.js";
import { sleep, withTimeout } from "./harness.js";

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
	for (const take of [true, false]) {
		const before = sessions.length;
		const worker = new Worker(
			new URL("./blocked-connect-worker.ts", import.meta.url).href,
		);
		const blocking = new Promise<void>((resolve) =>
			worker.addEventListener("message", () => resolve(), { once: true }),
		);
		const gate = new Int32Array(new SharedArrayBuffer(4));
		worker.postMessage({ port: server.address.port, take, gate: gate.buffer });
		await withTimeout(blocking, 8000, "the worker blocks");
		await withTimeout(
			(async () => {
				while (sessions.length === before) await sleep(5);
			})(),
			8000,
			"server session",
		);
		const session = sessions[before] as ServerSession;
		if (!take) await sleep(100);
		terminateConnectWorker(worker, gate);
		const info = await withTimeout(session.closed, 5000, "session closes");
		process.stdout.write(`${JSON.stringify(info)}\n`);
	}
} finally {
	await withTimeout(server.close(), 5000, "server close");
	cert.cleanup();
}
