/**
 * The wasm `rateLimits` accept the native names (`streamsPerSec`,
 * `streamsBurst`, `datagramsPerSec`, `datagramsBurst`) as aliases of their own
 * (`streamOpens*`, `datagramsIngress*`), so one `rateLimits` object configures
 * either engine. Naming one limit both ways is refused.
 */

import { describe, expect, test } from "bun:test";
import {
	createWasmServer,
	normalizeWasmEndpointOptions,
	type WasmRateLimitOptions,
} from "../../../src/wasm/api.js";
import type { WasmModule } from "../../../src/wasm/endpoint/endpoint.js";
import {
	E_INVALID_ARGUMENT,
	WebTransportError,
} from "../../../src/shared/errors.js";
import { InMemoryRelay } from "../../../src/wasm/transport/wasm-relay.js";

const ALIASED = {
	streamsPerSec: 7,
	streamsBurst: 9,
	datagramsPerSec: 11,
	datagramsBurst: 13,
} satisfies WasmRateLimitOptions;

const ENGINE_NAMES = {
	streamOpensPerSec: 7,
	streamOpensBurst: 9,
	datagramsIngressPerSec: 11,
	datagramsIngressBurst: 13,
};

/** A module that records the endpoint config the engine is created with. */
function recordingModule(configs: unknown[]): WasmModule {
	const base = {
		wt_new_endpoint_with_options: (configJson: string) => {
			configs.push(JSON.parse(configJson));
			return JSON.stringify({ eid: 1 });
		},
		wt_poll_transmits: () => new Uint8Array(),
		wt_poll_event: () => undefined,
		wt_next_timeout_ms: () => -1,
		wt_take_last_error: () => "",
		wt_governor_snapshot: () => "{}",
		wt_close_all() {},
		wt_close_endpoint() {},
	} satisfies Partial<WasmModule>;
	return new Proxy(base as unknown as WasmModule, {
		get(target, key) {
			return Reflect.get(target, key) ?? (() => 0);
		},
	});
}

function refusal(call: () => unknown): WebTransportError {
	let caught: unknown;
	try {
		call();
	} catch (error) {
		caught = error;
	}
	expect(caught).toBeInstanceOf(WebTransportError);
	const error = caught as WebTransportError;
	expect(error.code).toBe(E_INVALID_ARGUMENT);
	return error;
}

describe("wasm rateLimits native-name aliases", () => {
	test("normalise to the wasm names", () => {
		const n = normalizeWasmEndpointOptions({ rateLimits: ALIASED });
		expect(n.rateLimits).toMatchObject(ENGINE_NAMES);
		expect(Object.keys(n.rateLimits).sort()).toEqual(
			[
				"datagramsIngressBurst",
				"datagramsIngressPerSec",
				"handshakesBurst",
				"handshakesPerSec",
				"streamOpensBurst",
				"streamOpensPerSec",
			].sort(),
		);
	});

	test("reach the engine as the wasm names", () => {
		const configs: unknown[] = [];
		const manager = createWasmServer(
			recordingModule(configs),
			new InMemoryRelay().a,
			() => {},
			"127.0.0.1:4433",
			"127.0.0.1:5544",
			{ rateLimits: ALIASED },
		);
		try {
			expect(configs).toHaveLength(1);
			const { rateLimits } = configs[0] as { rateLimits: object };
			expect(rateLimits).toEqual({
				handshakesPerSec: 20,
				handshakesBurst: 40,
				...ENGINE_NAMES,
			});
		} finally {
			manager.close();
		}
	});

	test("are validated like the wasm names, under the name given", () => {
		const error = refusal(() =>
			normalizeWasmEndpointOptions({ rateLimits: { streamsPerSec: 1.5 } }),
		);
		expect(error.message).toBe(
			"E_INVALID_ARGUMENT: rateLimits.streamsPerSec must be a finite integer",
		);
		const burst = refusal(() =>
			normalizeWasmEndpointOptions({
				rateLimits: { datagramsPerSec: 10, datagramsBurst: 5 },
			}),
		);
		expect(burst.message).toBe(
			"E_INVALID_ARGUMENT: rateLimits.datagramsBurst must be >= rateLimits.datagramsPerSec",
		);
	});

	test("naming one limit both ways is refused, naming both spellings", () => {
		const pairs: Array<[string, string]> = [
			["streamOpensPerSec", "streamsPerSec"],
			["streamOpensBurst", "streamsBurst"],
			["datagramsIngressPerSec", "datagramsPerSec"],
			["datagramsIngressBurst", "datagramsBurst"],
		];
		for (const [wasmName, nativeName] of pairs) {
			const error = refusal(() =>
				normalizeWasmEndpointOptions({
					rateLimits: { [wasmName]: 1000, [nativeName]: 1000 },
				}),
			);
			expect(error.message).toBe(
				`E_INVALID_ARGUMENT: rateLimits.${wasmName} and rateLimits.${nativeName} name the same limit; pass one`,
			);
		}
	});

	test("an alias set to undefined is absent, not a conflict", () => {
		const n = normalizeWasmEndpointOptions({
			rateLimits: { streamOpensPerSec: 5, streamsPerSec: undefined },
		});
		expect(n.rateLimits.streamOpensPerSec).toBe(5);
	});
});
