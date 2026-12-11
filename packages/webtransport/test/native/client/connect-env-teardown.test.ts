/**
 * A worker torn down with a native session open: whether it took the session
 * or was torn down between the established connect and its callback, the
 * addon closes the session with the worker's environment instead of keeping
 * it, and its connection, for the life of the process.
 */
import { describe, expect, it } from "bun:test";
import { createServer, type ServerSession } from "../../../src/index.js";
import { generateCertForNames } from "../../helpers/certs.js";
import { sleep, withTimeout } from "../../helpers/harness.js";

// The connect callback cannot be delivered to a worker that is already gone,
// so a terminate that lands before the connect is established ends the
// session down that path instead of the teardown hook's.
const UNDELIVERED_REASON =
	"E_INTERNAL: connect callback delivery failed: Closing";

async function withBlockedConnectWorker(
	take: boolean,
	run: (worker: Worker, session: () => Promise<ServerSession>) => Promise<void>,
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
	try {
		const blocking = new Promise<void>((resolve) =>
			worker.addEventListener("message", () => resolve(), { once: true }),
		);
		worker.postMessage({ port: server.address.port, take });
		await withTimeout(blocking, 8000, "the worker blocks");
		await run(worker, async () => {
			await withTimeout(
				(async () => {
					while (sessions.length === 0) await sleep(5);
				})(),
				8000,
				"server session",
			);
			const [session] = sessions;
			if (!session) throw new Error("no server session");
			return session;
		});
	} finally {
		worker.terminate();
		await withTimeout(server.close(), 5000, "server close");
		cert.cleanup();
	}
}

describe("a native session whose worker is torn down", () => {
	it("closes when the worker never took it", async () => {
		await withBlockedConnectWorker(false, async (worker, serverSession) => {
			const session = await serverSession();
			// Gives the client time to register the established session, so
			// the teardown hook is what closes it; the order is not assumed.
			await sleep(100);
			worker.terminate();
			const info = await withTimeout(
				session.closed,
				3000,
				"the untaken session closes",
			);
			expect(info.code).toBe(0);
			expect(["", UNDELIVERED_REASON]).toContain(info.reason ?? "(none)");
		});
	}, 20_000);

	it("closes when the worker took it and still holds it", async () => {
		await withBlockedConnectWorker(true, async (worker, serverSession) => {
			const session = await serverSession();
			worker.terminate();
			const info = await withTimeout(
				session.closed,
				3000,
				"the held session closes",
			);
			expect(info).toEqual({ code: 0, reason: "" });
		});
	}, 20_000);
});
