/**
 * New public options objects must reject malformed values instead of silently
 * coercing them: an unknown sink `overflow` must not quietly become lossless
 * blocking, a negative timeout must not quietly disable a deadline, and a bad
 * explicit QUIC window must not quietly fall back to the derived one.
 */

import { describe, expect, it } from "bun:test";
import {
	connect,
	createServer,
	E_INVALID_ARGUMENT,
	WebTransport,
} from "../../src/index.js";
import {
	normalizeRingBytes,
	openReadSinkOnNativeHandle,
	type SinkCapableNativeHandle,
	validateStreamSinkOptions,
} from "../../src/sink/sink.js";
import {
	openWasmReadSink,
	type WasmSinkStream,
} from "../../src/sink/wasm-sink.js";
import { nextPort } from "../helpers/network.js";

const FRAMING = {
	headerBytes: 4,
	lengthOffset: 0,
	lengthWidth: 4,
	maxFrameBytes: 1024,
};

const BAD_SINK_OPTIONS: [string, unknown][] = [
	["overflow drop-oldest", { overflow: "drop-oldest" }],
	["overflow empty", { overflow: "" }],
	["clock utc", { clock: "utc" }],
	["clock non-string", { clock: 1 }],
	["backpressureTimeoutMs -1", { backpressureTimeoutMs: -1 }],
	["backpressureTimeoutMs 0", { backpressureTimeoutMs: 0 }],
	["backpressureTimeoutMs NaN", { backpressureTimeoutMs: Number.NaN }],
	["backpressureTimeoutMs Infinity", { backpressureTimeoutMs: Infinity }],
	["backpressureTimeoutMs 1.5", { backpressureTimeoutMs: 1.5 }],
	["backpressureTimeoutMs 2**31", { backpressureTimeoutMs: 2 ** 31 }],
	["idleTimeoutMs -1", { idleTimeoutMs: -1 }],
	["idleTimeoutMs NaN", { idleTimeoutMs: Number.NaN }],
	["idleTimeoutMs Infinity", { idleTimeoutMs: Infinity }],
	["idleTimeoutMs string", { idleTimeoutMs: "5" }],
	["ringBytes NaN", { ringBytes: Number.NaN }],
	["ringBytes string", { ringBytes: "4096" }],
	["ringBytes -1", { ringBytes: -1 }],
	["framing not an object", { framing: 4 }],
	["framing lengthWidth 3", { framing: { ...FRAMING, lengthWidth: 3 } }],
	["framing endianness", { framing: { ...FRAMING, endianness: "middle" } }],
	[
		"framing lengthIncludesHeader",
		{ framing: { ...FRAMING, lengthIncludesHeader: "yes" } },
	],
	["framing headerBytes -1", { framing: { ...FRAMING, headerBytes: -1 } }],
	["options not an object", 7],
];

const neverNative = new Proxy({} as SinkCapableNativeHandle, {
	get: () => {
		throw new Error("the native handle must not be reached");
	},
});
const neverWasm = new Proxy({} as WasmSinkStream, {
	get: () => {
		throw new Error("the wasm stream must not be reached");
	},
});

describe("openReadSink options", () => {
	for (const [label, opts] of BAD_SINK_OPTIONS) {
		it(`rejects ${label} with E_SINK_BAD_OPTIONS on both backends`, () => {
			expect(() => validateStreamSinkOptions(opts)).toThrow(
				/^E_SINK_BAD_OPTIONS: /,
			);
			expect(() =>
				openReadSinkOnNativeHandle(neverNative, opts as never),
			).toThrow(/^E_SINK_BAD_OPTIONS: /);
			expect(() => openWasmReadSink(neverWasm, opts as never)).toThrow(
				/^E_SINK_BAD_OPTIONS: /,
			);
		});
	}

	it("normalizes positive requests to a bounded power of two", () => {
		expect(normalizeRingBytes(undefined)).toBe(4 * 1024 * 1024);
		expect(normalizeRingBytes(1)).toBe(65_536);
		expect(normalizeRingBytes(65_536)).toBe(65_536);
		expect(normalizeRingBytes(65_536.5)).toBe(131_072);
		expect(normalizeRingBytes(2 ** 30 + 1)).toBe(2 ** 30);
	});

	it("accepts documented sink settings", () => {
		for (const opts of [
			undefined,
			{},
			{ overflow: "block" },
			{ overflow: "drop-newest", idleTimeoutMs: 0 },
			{ clock: "monotonic" },
			{ clock: "wall" },
			{ backpressureTimeoutMs: 1, idleTimeoutMs: 2 ** 31 - 1 },
			{ ringBytes: 65_536.5 },
			...([1, 2, 4, 8] as const).map((lengthWidth) => ({
				framing: {
					...FRAMING,
					headerBytes: 8,
					lengthWidth,
					endianness: "le",
					lengthIncludesHeader: true,
				},
			})),
			{
				framing: {
					...FRAMING,
					lengthWidth: 8,
					endianness: "be",
					lengthIncludesHeader: false,
				},
			},
		]) {
			expect(() => validateStreamSinkOptions(opts)).not.toThrow();
		}
	});
});

describe("limits and rateLimits values outside their documented range", () => {
	// [field, a value below its floor or not an integer, the floor value itself]
	const LIMITS: [string, unknown[], number][] = [
		["maxSessions", [0, -1, 1.5], 1],
		["maxHandshakesInFlight", [0, -3, 2.5], 1],
		["maxStreamsPerSessionBidi", [-1, 0.5], 0],
		["maxStreamsPerSessionUni", [-1, 0.5], 0],
		["maxStreamsGlobal", [-1, 7.25], 0],
		["maxDatagramSize", [0, -1, 1200.5], 1],
		["maxQueuedBytesGlobal", [-1, 1.5], 0],
		["maxQueuedBytesPerSession", [-1, 1.5], 0],
		["maxQueuedBytesPerStream", [-1, 0, 1.5], 1],
		["backpressureTimeoutMs", [0, 99, -5, 100.5], 100],
		["handshakeTimeoutMs", [0, 50, 99, 150.5], 100],
		["idleTimeoutMs", [0, 500, 999, 1000.5], 1000],
		["keepAliveIntervalMs", [-1, 2.5], 0],
		["streamIdleWarningMs", [-1, 2.5], 0],
	];
	const RATE_LIMITS: [string, unknown[], number][] = [
		["handshakesPerSec", [-1], 0],
		["handshakesBurst", [-1, 1.5], 0],
		["handshakesBurstPerPrefix", [-1, 1.5], 0],
		["streamsPerSec", [-0.5], 0],
		["streamsBurst", [-1, 1.5], 0],
		["datagramsPerSec", [-1], 0],
		["datagramsBurst", [-1, 1.5], 0],
	];

	const server = (extra: Record<string, unknown>) =>
		createServer({
			host: "127.0.0.1",
			port: 0,
			tls: { certPem: "", keyPem: "" },
			onSession: () => {},
			...extra,
		} as never);

	for (const [key, bads, floor] of LIMITS) {
		it(`createServer and connect reject limits.${key} below ${floor} or fractional`, async () => {
			for (const bad of bads) {
				expect(() => server({ limits: { [key]: bad } })).toThrow(
					new RegExp(`^${E_INVALID_ARGUMENT}: limits\\.${key} must be`),
				);
				await expect(
					connect("https://127.0.0.1:1", {
						tls: { insecureSkipVerify: true },
						limits: { [key]: bad } as never,
					}),
				).rejects.toMatchObject({ code: E_INVALID_ARGUMENT });
			}
			// The floor itself is valid and behaves exactly as before.
			const ok = server({ limits: { [key]: floor } });
			await ok.close();
		});
	}

	for (const [key, bads, floor] of RATE_LIMITS) {
		it(`createServer rejects rateLimits.${key} below ${floor} or fractional`, async () => {
			for (const bad of bads) {
				expect(() => server({ rateLimits: { [key]: bad } })).toThrow(
					new RegExp(`^${E_INVALID_ARGUMENT}: rateLimits\\.${key} must be`),
				);
			}
			const ok = server({ rateLimits: { [key]: floor } });
			await ok.close();
		});
	}

	it("rates may be fractional", async () => {
		const ok = server({ rateLimits: { handshakesPerSec: 0.5 } });
		await ok.close();
	});

	it("new WebTransport rejects a sub-floor limit too", async () => {
		const wt = new WebTransport("https://127.0.0.1:1", {
			limits: { idleTimeoutMs: 500 },
		});
		await expect(wt.ready).rejects.toMatchObject({
			code: E_INVALID_ARGUMENT,
			message: expect.stringMatching(/limits\.idleTimeoutMs must be/),
		});
	});
});

describe("explicit QUIC window options", () => {
	const BAD = [0, -1, 1.5, Number.NaN, Infinity, 2 ** 53, "65536"];
	for (const key of [
		"streamReceiveWindow",
		"receiveWindow",
		"sendWindow",
	] as const) {
		it(`createServer rejects a malformed limits.${key}`, () => {
			for (const bad of BAD) {
				expect(() =>
					createServer({
						port: 0,
						tls: { certPem: "", keyPem: "" },
						limits: { [key]: bad } as never,
						onSession: () => {},
					}),
				).toThrow(
					new RegExp(`^${E_INVALID_ARGUMENT}: limits\\.${key} must be`),
				);
			}
		});

		it(`connect rejects a malformed limits.${key}`, async () => {
			for (const bad of BAD) {
				await expect(
					connect(`https://127.0.0.1:${nextPort(27_800, 60)}`, {
						tls: { insecureSkipVerify: true },
						limits: { [key]: bad } as never,
					}),
				).rejects.toThrow(
					new RegExp(`^${E_INVALID_ARGUMENT}: limits\\.${key} must be`),
				);
			}
		});
	}
});

describe("explicit null is never read as omitted", () => {
	for (const key of [
		"framing",
		"overflow",
		"clock",
		"backpressureTimeoutMs",
		"idleTimeoutMs",
		"ringBytes",
	]) {
		it(`openReadSink rejects ${key}: null on both backends`, () => {
			const opts = { [key]: null };
			expect(() => validateStreamSinkOptions(opts)).toThrow(
				/^E_SINK_BAD_OPTIONS: /,
			);
			expect(() =>
				openReadSinkOnNativeHandle(neverNative, opts as never),
			).toThrow(/^E_SINK_BAD_OPTIONS: /);
			expect(() => openWasmReadSink(neverWasm, opts as never)).toThrow(
				/^E_SINK_BAD_OPTIONS: /,
			);
		});
	}

	it("openReadSink rejects options: null", () => {
		expect(() => validateStreamSinkOptions(null)).toThrow(
			/^E_SINK_BAD_OPTIONS: options must be an object/,
		);
	});

	const SERVER_NULLS: [string, Record<string, unknown>][] = [
		["egressPacer", { egressPacer: null }],
		["quicLb", { quicLb: null }],
		["reusePort", { reusePort: null }],
		["reusePortSteering", { reusePortSteering: null }],
		["limits", { limits: null }],
		["rateLimits", { rateLimits: null }],
		["limits.maxSessions", { limits: { maxSessions: null } }],
		["limits.keepAliveIntervalMs", { limits: { keepAliveIntervalMs: null } }],
		["limits.streamReceiveWindow", { limits: { streamReceiveWindow: null } }],
		["limits.receiveWindow", { limits: { receiveWindow: null } }],
		["limits.sendWindow", { limits: { sendWindow: null } }],
		["rateLimits.handshakesPerSec", { rateLimits: { handshakesPerSec: null } }],
		[
			"rateLimits.handshakesBurstPerPrefix",
			{ rateLimits: { handshakesBurstPerPrefix: null } },
		],
	];
	for (const [label, extra] of SERVER_NULLS) {
		it(`createServer rejects ${label}: null with E_INVALID_ARGUMENT`, () => {
			let thrown: unknown;
			try {
				createServer({
					port: 0,
					tls: { certPem: "", keyPem: "" },
					onSession: () => {},
					...extra,
				} as never);
			} catch (error) {
				thrown = error;
			}
			expect((thrown as { code?: string })?.code).toBe(E_INVALID_ARGUMENT);
			expect((thrown as Error)?.message).toBe(
				`E_INVALID_ARGUMENT: ${label} must not be null`,
			);
		});
	}

	for (const [label, limits] of [
		["limits", null],
		["limits.receiveWindow", { receiveWindow: null }],
		["limits.idleTimeoutMs", { idleTimeoutMs: null }],
	] as const) {
		it(`connect rejects ${label}: null with E_INVALID_ARGUMENT`, async () => {
			await expect(
				connect(`https://127.0.0.1:${nextPort(27_800, 60)}`, {
					tls: { insecureSkipVerify: true },
					limits: limits as never,
				}),
			).rejects.toThrow(/^E_INVALID_ARGUMENT: limits/);
		});
	}
});

describe("arrays and other non-plain objects are never option containers", () => {
	const NOT_PLAIN: [string, unknown][] = [
		["[]", []],
		["a Map", new Map()],
		["a Date", new Date(0)],
		["a function", () => {}],
	];

	for (const [label, value] of NOT_PLAIN) {
		it(`openReadSink rejects options and framing as ${label} on both backends`, () => {
			for (const opts of [value, { framing: value }]) {
				expect(() => validateStreamSinkOptions(opts)).toThrow(
					/^E_SINK_BAD_OPTIONS: (options|framing) must be an object/,
				);
				expect(() =>
					openReadSinkOnNativeHandle(neverNative, opts as never),
				).toThrow(/^E_SINK_BAD_OPTIONS: /);
				expect(() => openWasmReadSink(neverWasm, opts as never)).toThrow(
					/^E_SINK_BAD_OPTIONS: /,
				);
			}
		});

		for (const field of [
			"egressPacer",
			"quicLb",
			"reusePortSteering",
			"limits",
			"rateLimits",
		]) {
			it(`createServer rejects ${field} as ${label} with E_INVALID_ARGUMENT`, () => {
				let thrown: unknown;
				try {
					createServer({
						port: 0,
						tls: { certPem: "", keyPem: "" },
						onSession: () => {},
						[field]: value,
					} as never);
				} catch (error) {
					thrown = error;
				}
				expect((thrown as { code?: string })?.code).toBe(E_INVALID_ARGUMENT);
				expect(String((thrown as Error)?.message)).toMatch(
					new RegExp(`${field} must be an object`),
				);
			});
		}

		it(`connect rejects limits as ${label} with E_INVALID_ARGUMENT`, async () => {
			await expect(
				connect(`https://127.0.0.1:${nextPort(27_800, 60)}`, {
					tls: { insecureSkipVerify: true },
					limits: value as never,
				}),
			).rejects.toThrow(/^E_INVALID_ARGUMENT: limits must be an object/);
		});
	}

	it("a null-prototype object is still a valid container", () => {
		const opts = Object.assign(Object.create(null), { overflow: "block" });
		expect(() => validateStreamSinkOptions(opts)).not.toThrow();
	});
});

it("descriptor clock follows the native wall bit independently of other flags", async () => {
	for (const [flags, clock] of [
		[1, "monotonic"],
		[5, "wall"],
	] as const) {
		const handle = openReadSinkOnNativeHandle(
			{
				openReadSink: () => ({
					flags,
					dataCapacity: 65536,
					wallAnchorUs: 0,
					monotonicAnchorUs: 0,
				}),
				sinkCloseBegin: () => true,
				sinkWaitExit: async () => true,
				sinkReleaseBuffer: () => true,
				sinkStats: () => null,
			},
			{ ringBytes: 65536, clock },
		);
		try {
			expect(handle.descriptor.clock).toBe(clock);
		} finally {
			await handle.close();
		}
	}
});
