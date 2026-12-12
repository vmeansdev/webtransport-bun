/**
 * Every refusal from the engine's endpoint constructor reaches JavaScript as a
 * `WebTransportError` with a stable code: options the engine cannot read
 * (only reachable by bypassing `normalizeWasmEndpointOptions`) are
 * `E_INVALID_ARGUMENT`, anything else `E_INTERNAL`. Until 1.0.0 those were a
 * plain `Error` ("wt_new_endpoint failed: ...") with no code.
 */

import { describe, expect, test } from "bun:test";
import { normalizeWasmEndpointOptions } from "../../../src/wasm/api.js";
import type {
	WasmModule,
	WasmSessionEvents,
} from "../../../src/wasm/endpoint/endpoint.js";
import { makeManagedEndpoint } from "../../../src/wasm/manager/manager-ops.js";
import {
	E_INTERNAL,
	E_INVALID_ARGUMENT,
	WebTransportError,
} from "../../../src/shared/errors.js";
import type { UdpTransport } from "../../../src/wasm/transport/wasm-relay.js";
import {
	loadWasmModule,
	wasmAvailable,
} from "../../helpers/wasm-availability.js";

const stubUdp: UdpTransport = {
	send: () => {},
	onPacket: () => {},
	close: () => {},
};

function construct(wasm: WasmModule, options: Record<string, unknown>) {
	try {
		makeManagedEndpoint({
			wasm,
			udp: stubUdp,
			isServer: true,
			addr: "127.0.0.1:4433",
			peerAddr: "127.0.0.1:0",
			options: options as never,
			events: {} as WasmSessionEvents,
		}).close();
		return "constructed";
	} catch (error) {
		if (!(error instanceof WebTransportError)) {
			return `${(error as Error).name}: ${(error as Error).message}`;
		}
		return { code: error.code, message: error.message };
	}
}

describe.skipIf(!wasmAvailable)("the engine's own option refusals", () => {
	test("limits and rate limits it cannot read are E_INVALID_ARGUMENT", async () => {
		const wasm = await loadWasmModule();
		const normalized = normalizeWasmEndpointOptions();
		expect(construct(wasm, normalized)).toBe("constructed");
		const cases: [Record<string, unknown>, string][] = [
			[
				{ ...normalized, limits: { ...normalized.limits, maxSessions: -1 } },
				"invalid limits.maxSessions",
			],
			[
				{
					...normalized,
					rateLimits: { ...normalized.rateLimits, handshakesPerSec: 1.5 },
				},
				"invalid rateLimits.handshakesPerSec",
			],
			[{ ...normalized, limits: undefined }, "limits missing"],
			[{ ...normalized, rateLimits: undefined }, "rateLimits missing"],
			[
				{ ...normalized, congestionControl: "bbr" },
				'congestionControl must be "default", "throughput", or "low-latency", got "bbr"',
			],
		];
		for (const [options, detail] of cases) {
			expect(construct(wasm, options)).toEqual({
				code: E_INVALID_ARGUMENT,
				message: `E_INVALID_ARGUMENT: ${detail}`,
			});
		}
	});
});

test("a refusal without a code is E_INTERNAL", () => {
	const wasm = {
		wt_new_endpoint_with_options: () =>
			JSON.stringify({ error: "config json: expected value" }),
	} as unknown as WasmModule;
	expect(construct(wasm, normalizeWasmEndpointOptions())).toEqual({
		code: E_INTERNAL,
		message: "E_INTERNAL: config json: expected value",
	});
});
