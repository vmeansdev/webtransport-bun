import { afterEach, describe, expect, jest, test } from "bun:test";
import {
	type GeneratedCert,
	type WasmCertModule,
	WasmCertRotator,
} from "../../../src/wasm/server/wasm-cert.js";

const DAY_MS = 24 * 60 * 60 * 1000;
const MAX_TIMER_MS = 2 ** 31 - 1;

function fakeWasm(): WasmCertModule & { calls: number[] } {
	const calls: number[] = [];
	return {
		calls,
		wt_generate_cert(_cn: string, validityDays: number) {
			calls.push(validityDays);
			return JSON.stringify({
				certPem: "c",
				keyPem: "k",
				certDerBase64: "d",
				hashBase64: "h",
			});
		},
	};
}

const rotators: WasmCertRotator[] = [];
function make(
	wasm: WasmCertModule,
	validityDays: number,
	onRotate: (c: GeneratedCert) => void,
	onError?: (e: unknown) => void,
): WasmCertRotator {
	const r = new WasmCertRotator(
		wasm,
		"localhost",
		validityDays,
		onRotate,
		onError,
	);
	rotators.push(r);
	return r;
}

afterEach(() => {
	for (const r of rotators.splice(0)) r.stop();
	jest.useRealTimers();
});

describe("WasmCertRotator scheduling", () => {
	test("stop cancels the outstanding timer and remains idempotent", () => {
		jest.useFakeTimers();
		const before = jest.getTimerCount();
		const r = make(fakeWasm(), 7, () => {});
		expect(jest.getTimerCount()).toBe(before + 1);
		r.stop();
		expect(jest.getTimerCount()).toBe(before);
		r.stop();
		expect(jest.getTimerCount()).toBe(before);
	});
	test("fractional validity clamps to one day", () => {
		jest.useFakeTimers();
		const wasm = fakeWasm();
		make(wasm, 0.5, () => {});
		expect(wasm.calls).toEqual([1]);
	});
	test("stopping inside onRotate leaves no replacement timer", () => {
		jest.useFakeTimers();
		const baseline = jest.getTimerCount();
		let rotations = 0;
		const rotator = make(fakeWasm(), 14, () => {
			rotations++;
			rotator.stop();
		});
		jest.advanceTimersByTime(12 * DAY_MS);
		expect(rotations).toBe(1);
		expect(jest.getTimerCount()).toBe(baseline);
	});
	for (const days of [7, 14, 20, 27, 30]) {
		test(`validityDays ${days} schedules exactly one rotation before the effective expiry`, () => {
			jest.useFakeTimers();
			const wasm = fakeWasm();
			let rotations = 0;
			make(wasm, days, () => {
				rotations++;
			});
			const effectiveDays = Math.min(14, days);
			const effectiveExpiry = effectiveDays * DAY_MS;

			const rotationAt = days === 7 ? 5.25 * DAY_MS : 12 * DAY_MS;
			jest.advanceTimersByTime(rotationAt - 1);
			expect(rotations).toBe(0);
			jest.advanceTimersByTime(1);
			expect(rotations).toBe(1);
			jest.advanceTimersByTime(effectiveExpiry - rotationAt - 1);
			expect(rotations).toBe(1);
			expect(wasm.calls).toEqual([effectiveDays, effectiveDays]);
		});
	}

	test("rotation delay never exceeds the setTimeout ceiling", () => {
		jest.useFakeTimers();
		const delays: number[] = [];
		const realSet = globalThis.setTimeout;
		globalThis.setTimeout = ((fn: () => void, ms?: number) => {
			delays.push(ms ?? 0);
			return realSet(fn, ms);
		}) as typeof setTimeout;
		try {
			make(fakeWasm(), 365, () => {});
		} finally {
			globalThis.setTimeout = realSet;
		}
		expect(delays.length).toBe(1);
		expect(delays[0]).toBeLessThanOrEqual(MAX_TIMER_MS);
		expect(delays[0]).toBe(12 * DAY_MS);
	});

	test("rejects non-finite or non-positive validityDays", () => {
		for (const bad of [0, -1, Number.NaN, Number.POSITIVE_INFINITY]) {
			expect(
				() => new WasmCertRotator(fakeWasm(), "localhost", bad, () => {}),
			).toThrow(RangeError);
		}
	});
});

describe("WasmCertRotator failures and stop", () => {
	test("a throwing onRotate is reported through onError and rotation is rescheduled", () => {
		jest.useFakeTimers();
		const errors: unknown[] = [];
		let attempts = 0;
		make(
			fakeWasm(),
			14,
			() => {
				attempts++;
				if (attempts === 1) throw new Error("boom");
			},
			(e) => errors.push(e),
		);
		jest.advanceTimersByTime(12 * DAY_MS);
		expect(attempts).toBe(1);
		expect(String(errors[0])).toContain("boom");
		expect(errors.length).toBe(1);
		jest.advanceTimersByTime(59_999);
		expect(attempts).toBe(1);
		jest.advanceTimersByTime(1);
		expect(attempts).toBe(2);
		expect(errors.length).toBe(1);
	});

	test("a throwing generateCert is reported and retried", () => {
		jest.useFakeTimers();
		const wasm = fakeWasm();
		const errors: unknown[] = [];
		make(
			wasm,
			14,
			() => {},
			(e) => errors.push(e),
		);
		const ok = wasm.wt_generate_cert;
		let fail = true;
		wasm.wt_generate_cert = (...a: Parameters<typeof ok>) => {
			if (fail) throw new Error("gen failed");
			return ok(...a);
		};
		jest.advanceTimersByTime(12 * DAY_MS);
		expect(errors.length).toBe(1);
		expect(errors[0]).toMatchObject({
			code: "E_INTERNAL",
			cause: { message: "gen failed" },
		});
		fail = false;
		jest.advanceTimersByTime(59_999);
		expect(wasm.calls).toEqual([14]);
		jest.advanceTimersByTime(1);
		expect(errors.length).toBe(1);
		expect(wasm.calls.length).toBe(2);
	});

	test("without onError a failure is logged and does not escape the timer", () => {
		jest.useFakeTimers();
		const logged: unknown[][] = [];
		const orig = console.error;
		console.error = (...a: unknown[]) => {
			logged.push(a);
		};
		try {
			make(fakeWasm(), 14, () => {
				throw new Error("boom");
			});
			expect(() => jest.advanceTimersByTime(12 * DAY_MS)).not.toThrow();
		} finally {
			console.error = orig;
		}
		expect(logged).toHaveLength(1);
		expect(String(logged[0]?.at(-1))).toContain("boom");
	});

	test("stop() cancels the pending rotation and prevents rescheduling", () => {
		jest.useFakeTimers();
		let rotations = 0;
		const r = make(fakeWasm(), 14, () => {
			rotations++;
		});
		r.stop();
		jest.advanceTimersByTime(40 * DAY_MS);
		expect(rotations).toBe(0);
	});

	test("real timers: validityDays 30 does not spin for 300 ms", async () => {
		let rotations = 0;
		make(fakeWasm(), 30, () => {
			rotations++;
		});
		await Bun.sleep(300);
		expect(rotations).toBe(0);
	}, 5000);
});
