/**
 * Cross-runtime behavior compatibility tests (S3).
 * Validates shared-app semantics: option validation, lifecycle, rejection consistency.
 * Linked to docs/PARITY_MATRIX.md rows.
 *
 * Option-validation + lifecycle cases honor WEBTRANSPORT_PARITY_BACKEND=wasm.
 * Native uses a silent UDP socket for handshake timeouts, WASM a relay.
 */

import { afterAll, beforeAll, describe, expect, test } from "bun:test";
import {
	E_HANDSHAKE_TIMEOUT,
	E_INVALID_ARGUMENT,
	E_QUEUE_FULL,
	E_UNSUPPORTED_ARGUMENT,
	WebTransport,
	WebTransportError,
} from "../../src/index.js";
import {
	createParityHarness,
	isWasmParityBackend,
	PARITY_BACKEND,
	type ParityHarness,
	skipWasmParityIfUnavailable,
} from "../helpers/parity-backend.js";

describe.skipIf(skipWasmParityIfUnavailable)(
	`parity compat (behavior-level) [${PARITY_BACKEND}]`,
	() => {
		let harness: ParityHarness;

		beforeAll(async () => {
			harness = await createParityHarness({ onSession: () => {} });
		});

		afterAll(async () => {
			await harness.close();
		});

		test("option validation: allowPooling+serverCertificateHashes emits NotSupportedError name (PARITY_MATRIX: Error model)", () => {
			try {
				harness.construct({
					allowPooling: true,
					serverCertificateHashes: [
						{ algorithm: "sha-256", value: new Uint8Array(32) },
					],
				});
			} catch (e) {
				expect(e).toBeInstanceOf(WebTransportError);
				expect((e as WebTransportError).code).toBe(E_UNSUPPORTED_ARGUMENT);
				expect((e as WebTransportError).name).toBe("NotSupportedError");
				return;
			}
			throw new Error("expected pooled pin validation to fail");
		});

		test("option validation: invalid congestionControl throws with code (PARITY_MATRIX: congestionControl)", () => {
			try {
				harness.construct({
					// @ts-expect-error invalid
					congestionControl: "invalid",
				});
			} catch (e) {
				expect(e).toBeInstanceOf(WebTransportError);
				expect((e as WebTransportError).code).toBe(E_INVALID_ARGUMENT);
				return;
			}
			throw new Error("expected invalid congestionControl to throw");
		});

		test("lifecycle ordering: ready resolves before closed (PARITY_MATRIX: Session lifecycle)", async () => {
			const wt = harness.construct({});
			const order: string[] = [];
			const closed = wt.closed.then(() => order.push("closed"));
			await wt.ready.then(() => order.push("ready"));
			expect(order).toEqual(["ready"]);
			wt.close();
			await closed;
			expect(order).toEqual(["ready", "closed"]);
		});
		test("strictW3CErrors: handshake timeout uses TimeoutError name when enabled", async () => {
			const err = await harness.handshakeTimeoutError({
				strictW3CErrors: true,
			});
			expect(err).toBeInstanceOf(WebTransportError);
			expect(err).toMatchObject({
				code: E_HANDSHAKE_TIMEOUT,
				name: "TimeoutError",
			});
		});

		test("strictW3CErrors: default preserves WebTransportError name", async () => {
			const err = await harness.handshakeTimeoutError({});
			expect(err).toBeInstanceOf(WebTransportError);
			expect(err).toMatchObject({
				code: E_HANDSHAKE_TIMEOUT,
				name: "WebTransportError",
			});
		});

		test.if(isWasmParityBackend())(
			"wasm handshake timeout is deterministic",
			async () => {
				const startedAt = performance.now();
				const err = (await harness.handshakeTimeoutError({
					strictW3CErrors: true,
				})) as WebTransportError;
				// The wasm relay drops packets for an unbound address, so the
				// deadline is the only possible outcome here.
				// The harness sets 150 ms. Allow a millisecond of timer quantization.
				expect(performance.now() - startedAt).toBeGreaterThanOrEqual(149);
				expect(err.code).toBe(E_HANDSHAKE_TIMEOUT);
				expect(err.name).toBe("TimeoutError");
			},
		);

		test("strictW3CErrors: validation errors use browser-style names", () => {
			try {
				harness.construct({
					strictW3CErrors: true,
					// @ts-expect-error invalid
					congestionControl: "invalid",
				});
			} catch (e) {
				expect(e).toBeInstanceOf(WebTransportError);
				expect((e as WebTransportError).code).toBe(E_INVALID_ARGUMENT);
				expect((e as WebTransportError).name).toBe("TypeError");
				return;
			}
			throw new Error("expected constructor to throw");
		});

		test("strictW3CErrors: queue pressure maps to QuotaExceededError", async () => {
			await expect(
				harness.queueFullDatagramError({ strictW3CErrors: true }),
			).rejects.toMatchObject({
				code: E_QUEUE_FULL,
				name: "QuotaExceededError",
			});
		});

		test("queue pressure keeps the plain WebTransportError name by default", async () => {
			await expect(harness.queueFullDatagramError({})).rejects.toMatchObject({
				code: E_QUEUE_FULL,
				name: "WebTransportError",
			});
		});

		test("close without observing ready settles closed (PARITY_MATRIX)", async () => {
			if (isWasmParityBackend()) {
				// The WASM facade wraps an established session. Use a fresh session
				// because the ordering test already closed the construction fixture.
				const wt = await harness.open({});
				wt.close();
				await expect(wt.closed).resolves.toMatchObject({
					closeCode: 0,
					reason: "",
				});
				return;
			}
			// Simulates parity-baseline "allowPooling options accepted": new WebTransport + close() without awaiting ready.
			// Connect will fail (no server); close() must absorb eventual rejection to prevent unhandled error.
			const wt = new WebTransport("https://127.0.0.1:59997", {
				allowPooling: true,
				tls: { insecureSkipVerify: true },
				limits: { handshakeTimeoutMs: 100 },
			});
			wt.close();
			await expect(wt.closed).rejects.toMatchObject({
				code: "E_SESSION_CLOSED",
				source: "session",
			});
		});
	},
);
