import { describe, expect, test } from "bun:test";
import {
	connectWasm,
	createWasmServer,
	DEFAULT_WASM_LIMITS,
	normalizeWasmEndpointOptions,
	serveOverUdp,
	type WasmLimitsOptions,
} from "../../../src/wasm/api.js";
import {
	decodeWasmEvent,
	dispatchDecodedWasmEvent,
} from "../../../src/wasm/endpoint/endpoint.js";
import { InMemoryRelay } from "../../../src/wasm/transport/wasm-relay.js";
import { noopWasm, seededBytes } from "../../helpers/wasm-limits-setup.js";

describe("wasm resource governor (WASM limits)", () => {
	test("exports authoritative v1 defaults", () => {
		expect(DEFAULT_WASM_LIMITS.maxSessions).toBe(2000);
		expect(DEFAULT_WASM_LIMITS.maxHandshakesInFlight).toBe(200);
		expect(DEFAULT_WASM_LIMITS.maxStreamsPerSessionBidi).toBe(200);
		expect(DEFAULT_WASM_LIMITS.maxStreamsPerSessionUni).toBe(200);
		expect(DEFAULT_WASM_LIMITS.maxStreamsGlobal).toBe(50_000);
		expect(DEFAULT_WASM_LIMITS.maxDatagramSize).toBe(1200);
		expect(DEFAULT_WASM_LIMITS.maxQueuedBytesGlobal).toBe(512 * 1024 * 1024);
		expect(DEFAULT_WASM_LIMITS.maxQueuedBytesPerSession).toBe(2 * 1024 * 1024);
		expect(DEFAULT_WASM_LIMITS.maxQueuedBytesPerStream).toBe(256 * 1024);
		expect(DEFAULT_WASM_LIMITS.backpressureTimeoutMs).toBe(5_000);
		expect(DEFAULT_WASM_LIMITS.handshakeTimeoutMs).toBe(10_000);
		expect(DEFAULT_WASM_LIMITS.idleTimeoutMs).toBe(60_000);
	});

	test("WASM event decoder property harness ignores arbitrary and malformed payloads without throwing", () => {
		const callbacks = {
			onConnected() {},
			onEstablished() {},
			onDatagram() {},
			onClosed() {},
			onSessionClosed() {},
			onStreamOpened() {},
			onStreamData() {},
			onStreamReset() {},
			onStreamStopped() {},
		};

		for (let seed = 1; seed <= 512; seed++) {
			const bytes = seededBytes(seed, seed % 31);
			expect(() => {
				const decoded = decodeWasmEvent(bytes);
				if (decoded) {
					dispatchDecodedWasmEvent(decoded, callbacks, () => false);
				}
			}).not.toThrow();
		}

		for (const bytes of [
			Uint8Array.of(),
			Uint8Array.of(3),
			Uint8Array.of(3, 0x40),
			Uint8Array.of(6, 1, 2, 1, 0x40),
			Uint8Array.of(255, 255, 255, 255, 255),
		]) {
			expect(decodeWasmEvent(bytes)).toBeNull();
		}
	});

	test("WASM event decoder property harness preserves host-token release on unhandled datagrams and null events", () => {
		const released: number[] = [];
		const decoded = decodeWasmEvent(
			Uint8Array.of(3, 0x01, 0x00, 0x01, 0xaa, 0x2a),
		);
		expect(decoded?.type).toBe("datagram");
		dispatchDecodedWasmEvent(decoded ?? null, {}, (token) => {
			released.push(token);
			return true;
		});
		expect(released).toEqual([42]);

		released.length = 0;
		expect(() =>
			dispatchDecodedWasmEvent(null, {}, (token) => {
				released.push(token);
				return true;
			}),
		).not.toThrow();
		expect(released).toEqual([]);
	});

	test("rejects invalid endpoint options before bind or allocation", async () => {
		let bindCalls = 0;
		const invalid = {
			limits: {
				maxQueuedBytesPerStream: 16,
				maxQueuedBytesGlobal: 32,
				maxQueuedBytesPerSession: 64,
			},
		} satisfies { limits: WasmLimitsOptions };

		const invalidBudget = {
			code: "E_INVALID_ARGUMENT",
			message:
				"E_INVALID_ARGUMENT: limits.maxQueuedBytesPerSession must be <= limits.maxQueuedBytesGlobal",
		};
		expect(() => normalizeWasmEndpointOptions(invalid)).toThrow(
			expect.objectContaining(invalidBudget),
		);

		expect(() =>
			createWasmServer(
				noopWasm,
				new InMemoryRelay().a,
				() => {},
				"0.0.0.0:443",
				"127.0.0.1:0",
				invalid,
			),
		).toThrow(expect.objectContaining(invalidBudget));

		await expect(
			serveOverUdp(
				noopWasm,
				async () => {
					bindCalls += 1;
					throw new Error("bind should not run");
				},
				{
					localPort: 4433,
					onSession() {},
					...invalid,
				},
			),
		).rejects.toMatchObject(invalidBudget);
		expect(bindCalls).toBe(0);
	});

	test("normalization accepts u32 max and rejects u32 max+1 before UDP bind", async () => {
		const max = 0xffff_ffff;
		expect(
			normalizeWasmEndpointOptions({ limits: { maxDatagramSize: max } }).limits
				.maxDatagramSize,
		).toBe(max);
		expect(() =>
			normalizeWasmEndpointOptions({ limits: { maxDatagramSize: max + 1 } }),
		).toThrow(/supported WASM integer range/);

		let bindCalls = 0;
		await expect(
			serveOverUdp(
				noopWasm,
				async () => {
					bindCalls += 1;
					throw new Error("bind must not run");
				},
				{
					localPort: 4433,
					onSession() {},
					limits: { maxDatagramSize: max + 1 },
				},
			),
		).rejects.toThrow(/supported WASM integer range/);
		expect(bindCalls).toBe(0);
	});

	test("normalization accepts optional wtMaxSessions and rejects out-of-range", () => {
		expect(
			normalizeWasmEndpointOptions({ wtMaxSessions: 4 }).wtMaxSessions,
		).toBe(4);
		for (const wtMaxSessions of [1, 256])
			expect(
				normalizeWasmEndpointOptions({ wtMaxSessions }).wtMaxSessions,
			).toBe(wtMaxSessions);
		expect(normalizeWasmEndpointOptions({}).wtMaxSessions).toBeUndefined();
		expect(() => normalizeWasmEndpointOptions({ wtMaxSessions: 0 })).toThrow(
			expect.objectContaining({
				code: "E_INVALID_ARGUMENT",
				message: "E_INVALID_ARGUMENT: wtMaxSessions must be a positive integer",
			}),
		);
		expect(() => normalizeWasmEndpointOptions({ wtMaxSessions: 257 })).toThrow(
			expect.objectContaining({
				code: "E_INVALID_ARGUMENT",
				message:
					"E_INVALID_ARGUMENT: wtMaxSessions exceeds the supported WASM integer range",
			}),
		);
	});

	test("normalization rejects timer values outside the host timer range", () => {
		const maxTimerMs = 0x7fff_ffff;
		expect(
			normalizeWasmEndpointOptions({
				limits: {
					backpressureTimeoutMs: maxTimerMs,
					handshakeTimeoutMs: maxTimerMs,
					idleTimeoutMs: maxTimerMs,
				},
			}),
		).toMatchObject({
			limits: {
				backpressureTimeoutMs: maxTimerMs,
				handshakeTimeoutMs: maxTimerMs,
				idleTimeoutMs: maxTimerMs,
			},
		});
		expect(() =>
			normalizeWasmEndpointOptions({
				limits: {
					backpressureTimeoutMs: maxTimerMs + 1,
				},
			}),
		).toThrow(/limits\.backpressureTimeoutMs must be <= 2147483647/);
	});

	test("connect validates client options before endpoint construction", async () => {
		const relay = new InMemoryRelay();
		await expect(
			connectWasm(
				noopWasm,
				relay.a,
				"localhost",
				"127.0.0.1:0",
				"127.0.0.1:4433",
				{
					limits: { maxDatagramSize: 0 },
				},
			),
		).rejects.toThrow(/maxDatagramSize/);
	});
});
