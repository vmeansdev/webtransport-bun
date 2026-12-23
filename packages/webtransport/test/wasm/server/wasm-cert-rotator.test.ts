import { afterEach, describe, expect, jest, test } from "bun:test";
import {
	type GeneratedCert,
	type WasmCertModule,
	WasmCertRotator,
} from "../../../src/wasm/server/wasm-cert.js";

const HOUR_MS = 60 * 60 * 1000;
const DAY_MS = 24 * 60 * 60 * 1000;
const MAX_TIMER_MS = 2 ** 31 - 1;
const CLOCK_START = Date.UTC(2026, 2, 1, 0, 0, 0, 321);
const FIRST_14_DAY_ROTATION = 12 * DAY_MS - HOUR_MS - 321;
function useClock() {
	jest.useFakeTimers();
	jest.setSystemTime(new Date(CLOCK_START));
}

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
				hashBase64: "h" + calls.length,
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
		useClock();
		const before = jest.getTimerCount();
		const r = make(fakeWasm(), 7, () => {});
		expect(jest.getTimerCount()).toBe(before + 1);
		r.stop();
		expect(jest.getTimerCount()).toBe(before);
		r.stop();
		expect(jest.getTimerCount()).toBe(before);
	});
	test("fractional validity clamps to one day", () => {
		useClock();
		const wasm = fakeWasm();
		make(wasm, 0.5, () => {});
		expect(wasm.calls).toEqual([1]);
	});
	test("stopping inside onRotate leaves no replacement timer", () => {
		useClock();
		const baseline = jest.getTimerCount();
		let rotations = 0;
		const rotator = make(fakeWasm(), 14, () => {
			rotations++;
			rotator.stop();
		});
		jest.advanceTimersByTime(FIRST_14_DAY_ROTATION);
		expect(rotations).toBe(1);
		expect(jest.getTimerCount()).toBe(baseline);
	});
	for (const [days, effectiveDays, hours] of [
		[0.5, 1, 17],
		[1, 1, 17],
		[7, 7, 125],
		[7.9, 7, 125],
		[8, 8, 143],
		[14, 14, 287],
		[20, 14, 287],
		[27, 14, 287],
		[30, 14, 287],
	] as const) {
		test(`validityDays ${days} schedules exactly one rotation before the effective expiry`, () => {
			useClock();
			const wasm = fakeWasm();
			const delivered: GeneratedCert[] = [];
			const rotator = make(wasm, days, (cert) => delivered.push(cert));
			const initial = rotator.currentCert;
			expect(initial.hashBase64, "first generated identity").toBe("h1");
			// From an integer-second start one hour behind the creation clock.
			const rotationAt = hours * HOUR_MS - 321;
			const effectiveExpiry = effectiveDays * DAY_MS - HOUR_MS - 321;
			jest.advanceTimersByTime(rotationAt - 1);
			expect(delivered, "not before the expiry margin").toHaveLength(0);
			jest.advanceTimersByTime(1);
			expect(delivered, "rotate at the expiry margin").toHaveLength(1);
			expect(delivered[0]?.hashBase64, "fresh replacement hash").toBe("h2");
			expect(delivered[0], "install delivered replacement").toBe(
				rotator.currentCert,
			);
			expect(initial.hashBase64, "previous identity unchanged").toBe("h1");
			jest.advanceTimersByTime(effectiveExpiry - rotationAt - 1);
			expect(delivered, "one rotation before first expiry").toHaveLength(1);
			expect(wasm.calls).toEqual([effectiveDays, effectiveDays]);
		});
	}

	test("rotation delay never exceeds the setTimeout ceiling", () => {
		useClock();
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
		expect(delays[0]).toBe(FIRST_14_DAY_ROTATION);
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
		useClock();
		const errors: unknown[] = [];
		let attempts = 0;
		const failure = new Error("boom");
		const deliveries: string[] = [];
		const r = make(
			fakeWasm(),
			14,
			(cert) => {
				deliveries.push(cert.hashBase64);
				attempts++;
				if (attempts === 1) throw failure;
			},
			(e) => errors.push(e),
		);
		jest.advanceTimersByTime(FIRST_14_DAY_ROTATION);
		expect(attempts).toBe(1);
		expect(errors[0], "original distribution failure").toBe(failure);
		expect(errors.length).toBe(1);
		jest.advanceTimersByTime(59_999);
		expect(attempts, "retry not before one minute").toBe(1);
		jest.advanceTimersByTime(1);
		expect(attempts, "retry at one minute").toBe(2);
		expect(deliveries, "retry distributes a new identity").toEqual([
			"h2",
			"h3",
		]);
		expect(r.currentCert.hashBase64).toBe("h3");
		expect(errors.length).toBe(1);
	});

	test("a throwing generateCert is reported and retried", () => {
		useClock();
		const wasm = fakeWasm();
		const errors: unknown[] = [];
		const r = make(
			wasm,
			14,
			() => {},
			(e) => errors.push(e),
		);
		const initial = r.currentCert;
		const failure = new Error("gen failed");
		const ok = wasm.wt_generate_cert;
		let fail = true;
		wasm.wt_generate_cert = (...a: Parameters<typeof ok>) => {
			if (fail) throw failure;
			return ok(...a);
		};
		jest.advanceTimersByTime(FIRST_14_DAY_ROTATION);
		expect(errors.length).toBe(1);
		expect(errors[0]).toMatchObject({
			code: "E_INTERNAL",
			cause: { message: "gen failed" },
		});
		expect((errors[0] as Error).cause, "original generation cause").toBe(
			failure,
		);
		expect(r.currentCert, "failed generation keeps existing certificate").toBe(
			initial,
		);
		fail = false;
		jest.advanceTimersByTime(59_999);
		expect(wasm.calls).toEqual([14]);
		jest.advanceTimersByTime(1);
		expect(errors.length).toBe(1);
		expect(wasm.calls).toEqual([14, 14]);
		expect(
			r.currentCert.hashBase64,
			"successful retry installs replacement",
		).toBe("h2");
	});

	test("without onError a failure is logged and does not escape the timer", () => {
		useClock();
		const logged: unknown[][] = [];
		const failure = new Error("boom");
		const orig = console.error;
		console.error = (...a: unknown[]) => {
			logged.push(a);
		};
		try {
			make(fakeWasm(), 14, () => {
				throw failure;
			});
			expect(() =>
				jest.advanceTimersByTime(FIRST_14_DAY_ROTATION),
			).not.toThrow();
		} finally {
			console.error = orig;
		}
		expect(logged).toHaveLength(1);
		expect(logged[0]?.at(-1), "log original distribution error").toBe(failure);
	});

	test("stop() cancels the pending rotation and prevents rescheduling", () => {
		useClock();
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

// Bun 1.3.14 loses the fake epoch during callbacks. Track simulated timer
// advances and synchronous work on a single wall clock at each deadline edge.
test("recalculate each deadline after generation and callback work", () => {
	useClock();
	const originalNow = Date.now;
	let elapsed = 0;
	const advance = (ms: number) => {
		elapsed += ms;
		jest.advanceTimersByTime(ms);
	};
	const module = fakeWasm();
	const generate = module.wt_generate_cert;
	module.wt_generate_cert = (...args) => {
		elapsed += 3000;
		return generate(...args);
	};
	let rotations = 0;
	try {
		Date.now = () => CLOCK_START + elapsed;
		make(module, 1, () => {
			rotations++;
			elapsed += 4000;
		});
		advance(17 * HOUR_MS - 321 - 3000 - 1);
		expect(rotations, "generation does not advance expiry").toBe(0);
		advance(1);
		expect(rotations, "generation time is charged").toBe(1);
		advance(17 * HOUR_MS - 7000 - 1);
		expect(rotations, "replacement waits for its own margin").toBe(1);
		advance(1);
		expect(rotations, "rotation work is charged").toBe(2);
	} finally {
		Date.now = originalNow;
	}
});

test("an overdue one-day replacement keeps the minimum timer delay", () => {
	useClock();
	const originalNow = Date.now;
	let elapsed = 0;
	const advance = (ms: number) => {
		elapsed += ms;
		jest.advanceTimersByTime(ms);
	};
	let rotations = 0;
	try {
		Date.now = () => CLOCK_START + elapsed;
		make(fakeWasm(), 0.25, () => {
			rotations++;
			if (rotations === 1) elapsed += 18 * HOUR_MS;
		});
		advance(17 * HOUR_MS - 321);
		expect(rotations).toBe(1);
		advance(999);
		expect(rotations, "overdue timer must not spin").toBe(1);
		advance(1);
		expect(rotations, "overdue timer resumes at one second").toBe(2);
	} finally {
		Date.now = originalNow;
	}
});

test("stop during an error report cancels the retry", () => {
	useClock();
	const base = jest.getTimerCount();
	const failure = new Error("distribution");
	const errors: unknown[] = [];
	const r = make(
		fakeWasm(),
		14,
		() => {
			throw failure;
		},
		(e) => {
			errors.push(e);
			r.stop();
		},
	);
	jest.advanceTimersByTime(FIRST_14_DAY_ROTATION);
	expect(errors[0]).toBe(failure);
	expect(jest.getTimerCount(), "stop prevents retry timer").toBe(base);
	jest.advanceTimersByTime(60000);
	expect(errors).toHaveLength(1);
});
