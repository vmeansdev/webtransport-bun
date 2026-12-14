import { describe, expect, it } from "bun:test";
import { createServer } from "../../../src/index.js";
import { generateCertForNames } from "../../helpers/certs.js";
import { runChild } from "../../helpers/child.js";

// A client that calls session.close() and then process.exit() straight away
// used to kill the addon's client thread before the close was sent, leaving
// its sessions open on the server until the 60 s idle timeout.
describe("client close survives an immediate process.exit()", () => {
	it("the server sees every session close", async () => {
		const cert = generateCertForNames(["localhost", "127.0.0.1"]);
		const server = createServer({
			port: 0,
			host: "127.0.0.1",
			tls: { certPem: cert.certPem, keyPem: cert.keyPem },
			rateLimits: {
				handshakesPerSec: 1000,
				handshakesBurst: 1000,
				handshakesBurstPerPrefix: 1000,
			},
			onSession: () => {},
		});
		try {
			const { exitCode, stdout, stderr } = await runChild(
				`const { connect } = await import(PUBLIC_MODULE);
const before = process.listenerCount("exit");
const url = "https://127.0.0.1:${server.address.port}/";
const sessions = await Promise.all(
	Array.from({ length: 20 }, () => connect(url, { tls: { insecureSkipVerify: true } })),
);
console.log("connected", sessions.length);
for (const s of sessions) s.close();
console.log("exit hooks", process.listenerCount("exit") - before);
process.exit(0);
`,
				{ WEBTRANSPORT_SUPPRESS_INSECURE_SKIP_VERIFY_WARN: "1" },
				20_000,
			);
			expect(exitCode, stderr).toBe(0);
			expect(stdout.split(/\r?\n/)).toContain("connected 20");
			expect(stdout.split(/\r?\n/)).toContain("exit hooks 1");

			const deadline = Date.now() + 5000;
			while (
				server.metricsSnapshot().sessionsActive > 0 &&
				Date.now() < deadline
			) {
				await Bun.sleep(50);
			}
			expect(server.metricsSnapshot().sessionsActive).toBe(0);
		} finally {
			await server.close();
			cert.cleanup();
		}
	}, 40_000);
});
