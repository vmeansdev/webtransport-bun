import { describe, expect, test } from "bun:test";
import {
	E_INVALID_ARGUMENT,
	WebTransportError,
} from "../../../src/shared/errors.js";
import {
	connectWasm,
	createWasmServer,
	normalizeWasmEndpointOptions,
} from "../../../src/wasm/api.js";
import { InMemoryRelay } from "../../../src/wasm/transport/wasm-relay.js";
import {
	loadWasmModule,
	wasmAvailable,
} from "../../helpers/wasm-availability.js";

const wasm = wasmAvailable
	? await loadWasmModule()
	: (null as unknown as Awaited<ReturnType<typeof loadWasmModule>>);

type Options = Parameters<typeof normalizeWasmEndpointOptions>[0];

type Fields = readonly [string, ...string[]];

const cases: ReadonlyArray<[string, Options, Fields]> = [
	[
		"non-integer limit",
		{ limits: { maxSessions: 1.5 } },
		["limits.maxSessions"],
	],
	[
		"NaN limit",
		{ limits: { maxSessions: Number.NaN } },
		["limits.maxSessions"],
	],
	[
		"Infinity limit",
		{ limits: { maxDatagramSize: Number.POSITIVE_INFINITY } },
		["limits.maxDatagramSize"],
	],
	[
		"limit below its floor",
		{ limits: { maxSessions: 0 } },
		["limits.maxSessions"],
	],
	[
		"negative limit",
		{ limits: { maxStreamsGlobal: -1 } },
		["limits.maxStreamsGlobal"],
	],
	[
		"limit over the u32 range",
		{ limits: { maxDatagramSize: 0xffff_ffff + 1 } },
		["limits.maxDatagramSize"],
	],
	[
		"stream limit over its ceiling",
		{ limits: { maxStreamsPerSessionBidi: 65_537, maxStreamsGlobal: 100_000 } },
		["limits.maxStreamsPerSessionBidi"],
	],
	[
		"timer over the host range",
		{ limits: { backpressureTimeoutMs: 2_147_483_648 } },
		["limits.backpressureTimeoutMs"],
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
		["limits.maxQueuedBytesPerStream", "limits.maxQueuedBytesPerSession"],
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
		["limits.maxQueuedBytesPerSession", "limits.maxQueuedBytesGlobal"],
	],
	[
		"cross-field bidi streams > global",
		{
			limits: {
				maxStreamsPerSessionBidi: 10,
				maxStreamsPerSessionUni: 3,
				maxStreamsGlobal: 5,
			},
		},
		["limits.maxStreamsPerSessionBidi", "limits.maxStreamsGlobal"],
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
		["limits.maxStreamsPerSessionUni", "limits.maxStreamsGlobal"],
	],
	[
		"cross-field handshake timeout > idle timeout",
		{ limits: { handshakeTimeoutMs: 2000, idleTimeoutMs: 1000 } },
		["limits.handshakeTimeoutMs", "limits.idleTimeoutMs"],
	],
	[
		"non-integer rate limit",
		{ rateLimits: { handshakesPerSec: 0.5 } },
		["rateLimits.handshakesPerSec"],
	],
	[
		"non-positive rate limit",
		{ rateLimits: { streamOpensBurst: 0 } },
		["rateLimits.streamOpensBurst"],
	],
	[
		"rateLimits handshake burst < rate",
		{ rateLimits: { handshakesPerSec: 10, handshakesBurst: 5 } },
		["rateLimits.handshakesBurst", "rateLimits.handshakesPerSec"],
	],
	[
		"rateLimits stream-open burst < rate",
		{ rateLimits: { streamOpensPerSec: 10, streamOpensBurst: 5 } },
		["rateLimits.streamOpensBurst", "rateLimits.streamOpensPerSec"],
	],
	[
		"rateLimits datagram burst < rate",
		{ rateLimits: { datagramsIngressPerSec: 10, datagramsIngressBurst: 5 } },
		["rateLimits.datagramsIngressBurst", "rateLimits.datagramsIngressPerSec"],
	],
	[
		"zero handshake rate",
		{ rateLimits: { handshakesPerSec: 0 } },
		["rateLimits.handshakesPerSec"],
	],
	["wtMaxSessions zero", { wtMaxSessions: 0 }, ["wtMaxSessions"]],
	["wtMaxSessions above 256", { wtMaxSessions: 257 }, ["wtMaxSessions"]],
	["wtMaxSessions non-integer", { wtMaxSessions: 1.5 }, ["wtMaxSessions"]],
	[
		"negative qpackMaxTableCapacity",
		{ qpackMaxTableCapacity: -1 },
		["qpackMaxTableCapacity"],
	],
	[
		"non-integer qpackBlockedStreams",
		{ qpackBlockedStreams: 1.5 },
		["qpackBlockedStreams"],
	],
];

function expectInvalidArgument(fn: () => unknown, fields: Fields): void {
	let thrown: unknown;
	try {
		fn();
	} catch (error) {
		thrown = error;
	}
	expect(thrown, "synchronous WebTransportError").toBeInstanceOf(
		WebTransportError,
	);
	expect((thrown as WebTransportError).code).toBe(E_INVALID_ARGUMENT);
	for (const field of fields) {
		const keys = (thrown as WebTransportError).message.match(
			/[A-Za-z_$][\w$]*(?:\.[A-Za-z_$][\w$]*)*/g,
		);
		expect(keys, "complete option key").toContain(field);
	}
}

describe("WASM option validation reports E_INVALID_ARGUMENT", () => {
	for (const [name, options, fields] of cases) {
		test(`normaliser: ${name}`, () => {
			expectInvalidArgument(
				() => normalizeWasmEndpointOptions(options),
				fields,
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
				["rateLimits.handshakesBurst", "rateLimits.handshakesPerSec"],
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
			expect(
				(rejection as WebTransportError).message,
				"connect names invalid session count",
			).toMatch(/\bwtMaxSessions\b/);
		},
	);
});
