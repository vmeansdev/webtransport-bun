/**
 * P0-D: Adversarial / abuse-resistance tests.
 */

import { describe, expect, it } from "bun:test";
import {
	connect,
	createServer,
	WebTransportError,
	E_RATE_LIMITED,
} from "../../../src/index.js";
import { withHarness, withTimeout, waitFor } from "../../helpers/harness.js";

describe("abuse resistance (P0-D)", () => {
	it("handshake burst limit is enforced", async () => {
		await withHarness(async (h) => {
			const burst = 5;

			const admitted = new Set<object>();
			const server = h.track(
				createServer({
					port: 0,
					host: "127.0.0.1",
					tls: { certPem: "", keyPem: "" },
					rateLimits: { handshakesBurst: burst },
					onSession: (session) => {
						admitted.add(session);
					},
				}),
			);
			const port = server.address.port;
			const attempts = 15;
			const connects = Array.from({ length: attempts }, () =>
				connect(`https://127.0.0.1:${port}`, {
					tls: { insecureSkipVerify: true },
				}).then((c) => h.track(c)),
			);
			const results = await withTimeout(
				Promise.allSettled(connects),
				15000,
				"burst settlement",
			);
			expect(
				results.filter((r) => r.status === "fulfilled"),
				"five sessions remain admitted",
			).toHaveLength(5);
			const failed = results.filter((r) => r.status === "rejected");
			expect(results.filter((r) => r.status === "fulfilled")).toHaveLength(
				burst,
			);
			expect(failed).toHaveLength(attempts - burst);
			expect(failed, "must exercise ten refused sessions").toHaveLength(10);
			for (const result of failed) {
				const refusal = result.reason;
				expect(refusal, "typed rate refusal").toBeInstanceOf(WebTransportError);
				expect(result.reason).toMatchObject({ code: E_RATE_LIMITED });
			}
			await waitFor(
				() => admitted.size,
				(n) => n === 5,
				2000,
				5,
				"all admitted sessions reached server",
			);
			const snapshot = server.metricsSnapshot();
			expect(snapshot.sessionsActive).toBe(5);
			expect(snapshot.limitExceededCount).toBe(0);
			expect(snapshot.rateLimitedCount).toBe(attempts - burst);
			expect(snapshot.datagramsDropped).toBe(0);
			expect(snapshot.datagramsDroppedRateLimited).toBe(0);
			for (const result of results)
				if (result.status === "fulfilled") result.value.close();
			await waitFor(
				() => server.metricsSnapshot().sessionsActive,
				(n) => n === 0,
				2000,
				5,
				"release burst sessions",
			);
			await withTimeout(server.close(), 2000, "burst shutdown");
		});
	}, 20000);
});
