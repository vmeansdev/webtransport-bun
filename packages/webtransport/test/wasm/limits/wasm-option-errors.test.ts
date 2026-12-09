import { describe, expect, test } from "bun:test";
import {
	connectWasm,
	createWasmServer,
	normalizeWasmEndpointOptions,
} from "../../../src/wasm/api.js";
import {
	E_INVALID_ARGUMENT,
	WebTransportError,
} from "../../../src/shared/errors.js";
import { InMemoryRelay } from "../../../src/wasm/transport/wasm-relay.js";
import {
	loadWasmModule,
	wasmAvailable,
} from "../../helpers/wasm-availability.js";

const wasm = wasmAvailable
	? await loadWasmModule()
	: (null as unknown as Awaited<ReturnType<typeof loadWasmModule>>);

type Options = Parameters<typeof normalizeWasmEndpointOptions>[0];

const cases: ReadonlyArray<[string, Options, RegExp]> = [
	[
		"non-integer limit",
		{ limits: { maxSessions: 1.5 } },
		/limits\.maxSessions must be an integer >= 1, got 1\.5/,
	],
	[
		"NaN limit",
		{ limits: { maxSessions: Number.NaN } },
		/limits\.maxSessions must be a finite number, got NaN/,
	],
	[
		"Infinity limit",
		{ limits: { maxDatagramSize: Number.POSITIVE_INFINITY } },
		/limits\.maxDatagramSize must be a finite number, got Infinity/,
	],
	[
		"limit below its floor",
		{ limits: { maxSessions: 0 } },
		/limits\.maxSessions must be an integer >= 1, got 0/,
	],
	[
		"negative limit",
		{ limits: { maxStreamsGlobal: -1 } },
		/limits\.maxStreamsGlobal must be an integer >= 0, got -1/,
	],
	[
		"limit over the u32 range",
		{ limits: { maxDatagramSize: 0xffff_ffff + 1 } },
		/exceeds the supported WASM integer range/,
	],
	[
		"stream limit over its ceiling",
		{ limits: { maxStreamsPerSessionBidi: 65_537, maxStreamsGlobal: 100_000 } },
		/limits\.maxStreamsPerSessionBidi must be <= 65536, got 65537/,
	],
	[
		"timer over the host range",
		{ limits: { backpressureTimeoutMs: 2_147_483_648 } },
		/limits\.backpressureTimeoutMs must be <= 2147483647, got 2147483648/,
	],
	[
		"cross-field per-stream > per-session queue",
		{
			limits: {
				maxQueuedBytesPerStream: 128,
				maxQueuedBytesPerSession: 64,
				maxQueuedBytesGlobal: 256,
			},
		},
		/limits\.maxQueuedBytesPerStream must be <= limits\.maxQueuedBytesPerSession/,
	],
	[
		"cross-field per-session > global queue",
		{
			limits: {
				maxQueuedBytesGlobal: 32,
				maxQueuedBytesPerSession: 64,
				maxQueuedBytesPerStream: 16,
			},
		},
		/limits\.maxQueuedBytesPerSession must be <= limits\.maxQueuedBytesGlobal/,
	],
	[
		"cross-field bidi streams > global",
		{ limits: { maxStreamsPerSessionBidi: 10, maxStreamsGlobal: 5 } },
		/limits\.maxStreamsPerSessionBidi must be <= limits\.maxStreamsGlobal/,
	],
	[
		"cross-field uni streams > global",
		{
			limits: {
				maxStreamsPerSessionBidi: 3,
				maxStreamsPerSessionUni: 10,
				maxStreamsGlobal: 5,
			},
		},
		/limits\.maxStreamsPerSessionUni must be <= limits\.maxStreamsGlobal/,
	],
	[
		"cross-field handshake timeout > idle timeout",
		{ limits: { handshakeTimeoutMs: 2000, idleTimeoutMs: 1000 } },
		/limits\.handshakeTimeoutMs must be <= limits\.idleTimeoutMs/,
	],
	[
		"non-integer rate limit",
		{ rateLimits: { handshakesPerSec: 0.5 } },
		/rateLimits\.handshakesPerSec must be a finite integer/,
	],
	[
		"non-positive rate limit",
		{ rateLimits: { streamOpensBurst: 0 } },
		/rateLimits\.streamOpensBurst must be a positive integer/,
	],
	[
		"rateLimits handshake burst < rate",
		{ rateLimits: { handshakesPerSec: 10, handshakesBurst: 5 } },
		/rateLimits\.handshakesBurst must be >= rateLimits\.handshakesPerSec/,
	],
	[
		"rateLimits stream-open burst < rate",
		{ rateLimits: { streamOpensPerSec: 10, streamOpensBurst: 5 } },
		/rateLimits\.streamOpensBurst must be >= rateLimits\.streamOpensPerSec/,
	],
	[
		"rateLimits datagram burst < rate",
		{ rateLimits: { datagramsIngressPerSec: 10, datagramsIngressBurst: 5 } },
		/rateLimits\.datagramsIngressBurst must be >= rateLimits\.datagramsIngressPerSec/,
	],
	[
		"wtMaxSessions zero",
		{ wtMaxSessions: 0 },
		/wtMaxSessions must be a positive integer/,
	],
	[
		"wtMaxSessions above 256",
		{ wtMaxSessions: 257 },
		/wtMaxSessions exceeds the supported/,
	],
	[
		"wtMaxSessions non-integer",
		{ wtMaxSessions: 1.5 },
		/wtMaxSessions must be a finite integer/,
	],
	[
		"negative qpackMaxTableCapacity",
		{ qpackMaxTableCapacity: -1 },
		/qpackMaxTableCapacity must be an integer between 0 and 65536, got -1/,
	],
	[
		"non-integer qpackBlockedStreams",
		{ qpackBlockedStreams: 1.5 },
		/qpackBlockedStreams must be an integer between 0 and 128, got 1.5/,
	],
];

function expectInvalidArgument(fn: () => unknown, detail: RegExp): void {
	let thrown: unknown;
	try {
		fn();
	} catch (error) {
		thrown = error;
	}
	expect(thrown).toBeInstanceOf(WebTransportError);
	expect((thrown as WebTransportError).code).toBe(E_INVALID_ARGUMENT);
	expect((thrown as WebTransportError).message).toMatch(
		/^E_INVALID_ARGUMENT: /,
	);
	expect((thrown as WebTransportError).message).toMatch(detail);
}

describe("WASM option validation reports E_INVALID_ARGUMENT", () => {
	for (const [name, options, detail] of cases) {
		test(`normaliser: ${name}`, () => {
			expectInvalidArgument(
				() => normalizeWasmEndpointOptions(options),
				detail,
			);
		});
	}

	test.skipIf(!wasmAvailable)(
		"createWasmServer throws E_INVALID_ARGUMENT synchronously",
		() => {
			expectInvalidArgument(
				() =>
					createWasmServer(
						wasm,
						new InMemoryRelay().endpoint({ address: "127.0.0.1", port: 4500 }),
						() => {},
						"127.0.0.1:4500",
						"127.0.0.1:0",
						{ rateLimits: { handshakesPerSec: 10, handshakesBurst: 5 } },
					),
				/rateLimits\.handshakesBurst must be >=/,
			);
		},
	);

	test.skipIf(!wasmAvailable)(
		"connectWasm rejects with E_INVALID_ARGUMENT",
		async () => {
			const relay = new InMemoryRelay();
			const rejection = await connectWasm(
				wasm,
				relay.endpoint({ address: "127.0.0.1", port: 4501 }),
				"localhost",
				"127.0.0.1:4501",
				"127.0.0.1:4500",
				{ wtMaxSessions: 0 },
			).then(
				() => null,
				(error: unknown) => error,
			);
			expect(rejection).toBeInstanceOf(WebTransportError);
			expect((rejection as WebTransportError).code).toBe(E_INVALID_ARGUMENT);
		},
	);
});
