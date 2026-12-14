/**
 * Pooling behavior tests.
 * Verifies allowPooling option triggers endpoint reuse and metrics.
 */

import { describe, expect, test } from "bun:test";
import { waitFor } from "../helpers/harness.js";
import {
	createParityHarness,
	isWasmParityBackend,
	type ParityHarness,
	skipWasmParityIfUnavailable,
} from "../helpers/parity-backend.js";

describe.skipIf(skipWasmParityIfUnavailable)("parity pooling", () => {
	async function withHarness(
		run: (harness: ParityHarness) => Promise<void>,
	): Promise<void> {
		const harness = await createParityHarness({ onSession: () => {} });
		try {
			await run(harness);
		} finally {
			await harness.close();
		}
	}

	test("allowPooling: true with identical options reuses pooled endpoint (pool hit)", async () => {
		await withHarness(async (harness) => {
			const before = harness.poolMetrics();
			await harness.openAndClose({ allowPooling: true });
			await harness.openAndClose({ allowPooling: true });
			const after = harness.poolMetrics();
			expect(after.misses).toBe(before.misses + 1);
			expect(after.hits).toBe(before.hits + 1);
		});
	});

	test("allowPooling: false uses dedicated (no pool hit for dedicated)", async () => {
		await withHarness(async (harness) => {
			const before = harness.poolMetrics();
			await harness.openAndClose({ allowPooling: false });
			await harness.openAndClose({ allowPooling: false });
			const after = harness.poolMetrics();
			expect(after.hits).toBe(before.hits);
			expect(after.misses).toBe(before.misses);
		});
	});

	test("allowPooling: true + serverCertificateHashes throws", async () => {
		await withHarness(async (harness) => {
			expect(() =>
				harness.construct({
					allowPooling: true,
					serverCertificateHashes: [
						{
							algorithm: "sha-256",
							value: new Uint8Array(32).fill(0),
						},
					],
				}),
			).toThrow(
				expect.objectContaining({
					name: "NotSupportedError",
					code: "E_UNSUPPORTED_ARGUMENT",
					message: expect.stringMatching(
						/cannot be used with allowPooling=true/,
					),
				}),
			);
		});
	});

	test("different compatibility keys do not reuse (requireUnreliable differs)", async () => {
		await withHarness(async (harness) => {
			const before = harness.poolMetrics();
			await harness.openAndClose({
				allowPooling: true,
				requireUnreliable: false,
			});
			await harness.openAndClose({
				allowPooling: true,
				requireUnreliable: true,
			});
			const after = harness.poolMetrics();
			expect(after.misses).toBe(before.misses + 2);
			expect(after.hits).toBe(before.hits);
		});
	});

	test("different compatibility keys do not reuse (congestionControl differs)", async () => {
		await withHarness(async (harness) => {
			const before = harness.poolMetrics();
			await harness.openAndClose({
				allowPooling: true,
				congestionControl: "throughput",
			});
			await harness.openAndClose({
				allowPooling: true,
				congestionControl: "low-latency",
			});
			const after = harness.poolMetrics();
			expect(after.misses).toBe(before.misses + 2);
			expect(after.hits).toBe(before.hits);
		});
	});

	test("different endpoint limits do not reuse (idleTimeoutMs differs)", async () => {
		await withHarness(async (harness) => {
			const before = harness.poolMetrics();
			await harness.openAndClose({
				allowPooling: true,
				limits: { idleTimeoutMs: 20_000 },
			});
			await harness.openAndClose({
				allowPooling: true,
				limits: { idleTimeoutMs: 40_000 },
			});
			const after = harness.poolMetrics();
			expect(after.misses).toBe(before.misses + 2);
			expect(after.hits).toBe(before.hits);
		});
	});

	test("same non-default congestionControl reuses pooled endpoint", async () => {
		await withHarness(async (harness) => {
			const before = harness.poolMetrics();
			await harness.openAndClose({
				allowPooling: true,
				congestionControl: "throughput",
			});
			await harness.openAndClose({
				allowPooling: true,
				congestionControl: "throughput",
			});
			const after = harness.poolMetrics();
			expect(after.misses).toBe(before.misses + 1);
			expect(after.hits).toBe(before.hits + 1);
		});
	});

	test("pool metrics snapshot returns hit/miss counters", async () => {
		await withHarness(async (harness) => {
			const s = harness.poolMetrics();
			expect(Number.isSafeInteger(s.hits)).toBe(true);
			expect(s.hits).toBeGreaterThanOrEqual(0);
			expect(Number.isSafeInteger(s.misses)).toBe(true);
			expect(s.misses).toBeGreaterThanOrEqual(0);
			// Eviction accounting differs by design: native splits idle from
			// broken, wasm keeps one combined counter.
			if (isWasmParityBackend()) {
				expect(Number.isSafeInteger(s.evictions)).toBe(true);
				expect(s.evictions).toBeGreaterThanOrEqual(0);
			} else {
				expect(Number.isSafeInteger(s.evictIdle)).toBe(true);
				expect(s.evictIdle).toBeGreaterThanOrEqual(0);
				expect(Number.isSafeInteger(s.evictBroken)).toBe(true);
				expect(s.evictBroken).toBeGreaterThanOrEqual(0);
			}
		});
	});

	test.skipIf(isWasmParityBackend())(
		"native failed pooled connects increment evictBroken",
		async () => {
			// Native-only: this asserts the dedicated `evictBroken` counter, which
			// the wasm pool does not keep separately (it has one `evictions` total).
			const harness = await createParityHarness({ onSession: () => {} });
			const before = harness.poolMetrics();

			try {
				for (let attempt = 0; attempt < 3; attempt++) {
					const error = await harness.handshakeTimeoutError({
						allowPooling: true,
					});
					expect(error).toMatchObject({ code: "E_HANDSHAKE_TIMEOUT" });
				}

				// The JS handshake timer can reject ready before native teardown evicts the endpoint.
				const expected = (before.evictBroken ?? 0) + 3;
				const after = await waitFor(
					() => harness.poolMetrics(),
					(s) => (s.evictBroken ?? 0) >= expected,
					2000,
					10,
					"three broken endpoint evictions",
				);
				expect(after.evictBroken).toBe(expected);
				expect(after.misses).toBe(before.misses + 3);
			} finally {
				await harness.close();
			}
		},
	);
});
