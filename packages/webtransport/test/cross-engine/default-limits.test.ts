/**
 * The exported defaults are what every createServer/connect merges under the
 * caller's options, so a write to them would silently change later defaults.
 */

import { describe, expect, it } from "bun:test";
import {
	DEFAULT_WASM_LIMITS,
	DEFAULT_WASM_RATE_LIMITS,
	normalizeWasmEndpointOptions,
} from "../../src/wasm/api.js";
import { DEFAULT_LIMITS, DEFAULT_RATE_LIMITS } from "../../src/index.js";

describe("exported default limits", () => {
	it("are frozen", () => {
		expect(Object.isFrozen(DEFAULT_LIMITS)).toBe(true);
		expect(Object.isFrozen(DEFAULT_RATE_LIMITS)).toBe(true);
	});

	it("reject writes instead of changing later defaults", () => {
		expect(() => {
			(DEFAULT_LIMITS as { maxSessions: number }).maxSessions = 1;
		}).toThrow(TypeError);
		expect(() => {
			(DEFAULT_RATE_LIMITS as { handshakesPerSec: number }).handshakesPerSec =
				0;
		}).toThrow(TypeError);
		expect(DEFAULT_LIMITS.maxSessions).toBe(2000);
		expect(DEFAULT_RATE_LIMITS.handshakesPerSec).toBe(20);
	});
});

describe("exported wasm default limits", () => {
	it("are frozen", () => {
		expect(Object.isFrozen(DEFAULT_WASM_LIMITS)).toBe(true);
		expect(Object.isFrozen(DEFAULT_WASM_RATE_LIMITS)).toBe(true);
	});

	it("reject writes instead of changing later defaults", () => {
		expect(() => {
			(DEFAULT_WASM_LIMITS as { maxSessions: number }).maxSessions = 7;
		}).toThrow(TypeError);
		expect(() => {
			(
				DEFAULT_WASM_RATE_LIMITS as { handshakesPerSec: number }
			).handshakesPerSec = 0;
		}).toThrow(TypeError);
		const normalized = normalizeWasmEndpointOptions({});
		expect(normalized.limits.maxSessions).toBe(2000);
		expect(normalized.rateLimits.handshakesPerSec).toBe(20);
	});

	it("are typed as numbers, not literals", () => {
		const limit: number = DEFAULT_WASM_LIMITS.maxSessions;
		const rate: number = DEFAULT_WASM_RATE_LIMITS.handshakesPerSec;
		// A literal type would make this comparison a compile error under
		// `tsc --noEmit` ("This comparison appears to be unintentional").
		expect(DEFAULT_WASM_LIMITS.maxSessions === 7).toBe(false);
		expect(limit + rate).toBe(2020);
	});
});
