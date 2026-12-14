/**
 * Parity baseline tests (Phase 0).
 * Freezes current WebTransport facade surface and key behaviors.
 * These tests must pass before any parity work; they catch regressions.
 *
 * Backend selector: WEBTRANSPORT_PARITY_BACKEND=wasm (requires wasm pkg).
 */

import { afterAll, beforeAll, describe, expect, test } from "bun:test";
import { WebTransport, WebTransportSendGroup } from "../../src/index.js";
import {
	WasmWebTransport,
	WasmWebTransportSendGroup,
} from "../../src/wasm/facade/wasm-webtransport.js";
import {
	createParityHarness,
	isWasmParityBackend,
	PARITY_BACKEND,
	type ParityHarness,
	skipWasmParityIfUnavailable,
} from "../helpers/parity-backend.js";

describe.skipIf(skipWasmParityIfUnavailable)(
	`parity baseline (Phase 0) [${PARITY_BACKEND}]`,
	() => {
		let harness: ParityHarness;

		beforeAll(async () => {
			harness = await createParityHarness({
				onSession: () => {},
			});
		});

		afterAll(async () => {
			await harness.close();
		});

		test("WebTransport facade has required members", async () => {
			const wt = await harness.open({});

			// Lifecycle
			expect(wt.ready).toBeInstanceOf(Promise);
			expect(wt.closed).toBeInstanceOf(Promise);
			expect(wt.draining).toBeInstanceOf(Promise);

			// Datagrams (WebTransportDatagramDuplexStream)
			expect("datagrams" in wt).toBe(true);
			expect(wt.datagrams).toBeDefined();
			expect(wt.datagrams.readable).toBeInstanceOf(ReadableStream);
			expect(wt.datagrams.writable).toBeInstanceOf(WritableStream);
			expect(typeof wt.datagrams.createWritable).toBe("function");
			expect(wt.datagrams.maxDatagramSize).toBeGreaterThan(0);
			expect(wt.datagrams.maxDatagramSize).toBeLessThanOrEqual(1200);

			// Streams
			expect(wt.incomingBidirectionalStreams).toBeInstanceOf(ReadableStream);
			expect(wt.incomingUnidirectionalStreams).toBeInstanceOf(ReadableStream);
			expect(typeof wt.createBidirectionalStream).toBe("function");
			expect(typeof wt.createUnidirectionalStream).toBe("function");
			expect(typeof wt.createSendGroup).toBe("function");
			expect(typeof wt.close).toBe("function");

			wt.close();
		});

		test("send groups come only from createSendGroup, as in W3C", async () => {
			const wt = await harness.open({});
			const group = wt.createSendGroup();
			const SendGroup = (isWasmParityBackend()
				? WasmWebTransportSendGroup
				: WebTransportSendGroup) as unknown as new (
				...args: unknown[]
			) => unknown;
			expect(group).toBeInstanceOf(SendGroup);
			expect(await group.getStats()).toEqual({ bytesSent: 0 });
			expect(() => new SendGroup()).toThrow(TypeError);
			expect(() => new SendGroup(wt, 0)).toThrow("Illegal constructor");
			wt.close();
		});

		test("WebTransport.getStats returns connection stats shape", async () => {
			const wt = await harness.open({});

			expect(typeof wt.getStats).toBe("function");
			const stats = await wt.getStats();
			expect(stats).toBeDefined();
			for (const value of [
				stats.bytesSent,
				stats.bytesReceived,
				stats.packetsSent,
				stats.packetsReceived,
			])
				expect(Number.isSafeInteger(value)).toBe(true);
			expect(stats.datagrams).toBeDefined();
			expect(stats.datagrams.droppedIncoming).toBe(0);
			// W3C: `datagrams` is required, its members are optional and an
			// unavailable stat is absent. The wasm engine cannot count expired
			// or lost datagrams and omits them (6285b4d8; docs/PARITY_MATRIX.md,
			// "getStats() members"); native reports all four.
			const uncounted = [
				stats.datagrams.expiredIncoming,
				stats.datagrams.expiredOutgoing,
				stats.datagrams.lostOutgoing,
			];
			if (isWasmParityBackend()) {
				for (const key of [
					"expiredIncoming",
					"expiredOutgoing",
					"lostOutgoing",
				])
					expect(key in stats.datagrams).toBe(false);
			} else {
				expect(uncounted).toEqual([0, 0, 0]);
				expect(stats).toHaveProperty("estimatedSendRate", null);
			}
			expect(stats.bytesSent).toBeGreaterThan(0);
			expect(stats.bytesReceived).toBeGreaterThan(0);
			expect(stats.packetsSent).toBeGreaterThan(0);
			expect(stats.packetsReceived).toBeGreaterThan(0);

			wt.close();
		});

		test("allowPooling and requireUnreliable options are accepted", () => {
			expect(() => {
				const wt = harness.construct({
					allowPooling: true,
				});
				wt.close();
			}).not.toThrow();
			expect(() => {
				const wt = harness.construct({
					requireUnreliable: true,
				});
				wt.close();
			}).not.toThrow();
		});

		test("datagrams.readable and datagrams.writable are Web Streams", async () => {
			const wt = await harness.open({});

			expect(wt.datagrams.readable).toBeInstanceOf(ReadableStream);
			expect(wt.datagrams.writable).toBeInstanceOf(WritableStream);

			wt.close();
		});

		test("supportsReliableOnly is false on the selected facade", () => {
			if (isWasmParityBackend()) {
				expect(WasmWebTransport.supportsReliableOnly).toBe(false);
			} else {
				expect(WebTransport.supportsReliableOnly).toBe(false);
			}
		});
	},
);
