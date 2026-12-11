/**
 * A worker torn down between an established connect and its callback never
 * takes the session. The addon closes it with the worker's environment
 * instead of keeping it, and its connection, for the life of the process.
 */
import { describe, expect, it } from "bun:test";
import { createServer, type ServerSession } from "../../../src/index.js";
import { generateCertForNames } from "../../helpers/certs.js";
import { sleep, withTimeout } from "../../helpers/harness.js";

describe("a connect whose worker is torn down before its callback", () => {
	it("closes the session the worker never took", async () => {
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
			new URL("../../helpers/busy-connect-worker.ts", import.meta.url).href,
		);
		try {
			worker.postMessage({ port: server.address.port });
			await withTimeout(
				(async () => {
					while (sessions.length === 0) await sleep(5);
				})(),
				8000,
				"server session",
			);
			await sleep(100);
			worker.terminate();
			const info = await withTimeout(
				sessions[0]!.closed,
				3000,
				"the untaken session closes",
			);
			expect(info).toEqual({ code: 0, reason: "" });
		} finally {
			worker.terminate();
			await withTimeout(server.close(), 5000, "server close");
			cert.cleanup();
		}
	}, 20_000);
});
