/**
 * P0-D: Adversarial / abuse-resistance tests.
 */

import { describe, expect, it } from "bun:test";
import { connect, createServer, E_RATE_LIMITED } from "../../../src/index.js";
import { withHarness } from "../../helpers/harness.js";

describe("abuse resistance (P0-D)", () => {
	it("handshake burst limit is enforced", async () => {
		await withHarness(async (h) => {
			const burst = 5;

			const server = h.track(
				createServer({
					port: 0,
					host: "127.0.0.1",
					tls: { certPem: "", keyPem: "" },
					rateLimits: { handshakesBurst: burst },
					onSession: () => {},
				}),
			);
			const port = server.address.port;
			const attempts = 15;
			const connects = Array.from({ length: attempts }, () =>
				connect(`https://127.0.0.1:${port}`, {
					tls: { insecureSkipVerify: true },
				}).then((c) => h.track(c)),
			);
			const results = await Promise.allSettled(connects);
			const failed = results.filter((r) => r.status === "rejected");
			expect(results.filter((r) => r.status === "fulfilled")).toHaveLength(
				burst,
			);
			expect(failed).toHaveLength(attempts - burst);
			for (const result of failed)
				expect(result.reason).toMatchObject({ code: E_RATE_LIMITED });
			const snapshot = server.metricsSnapshot();
			expect(snapshot.rateLimitedCount).toBe(attempts - burst);
			expect(snapshot.datagramsDropped).toBe(0);
			expect(snapshot.datagramsDroppedRateLimited).toBe(0);
		});
	}, 20000);
});
