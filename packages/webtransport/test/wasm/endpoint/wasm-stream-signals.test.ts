/**
 * A wasm stream's end-of-half signals reach their one consumer, also when
 * it subscribes after the signal was raised.
 */
import { describe, expect, test } from "bun:test";
import { StreamSignals } from "../../../src/wasm/session/stream-signals.js";

describe("wasm StreamSignals", () => {
	test("a reset, a stop and a session end reach a consumer subscribed first", () => {
		const signals = new StreamSignals();
		const seen: string[] = [];
		signals.onReset((code) => seen.push(`reset:${code}`));
		signals.onStopped((code) => seen.push(`stopped:${code}`));
		signals.onSessionEnded(() => seen.push("ended"));
		signals.reset(7);
		signals.stopped(8);
		signals.stopped(9);
		signals.sessionEnded();
		expect(seen).toEqual(["reset:7", "stopped:8", "ended"]);
		expect(signals.stopCode).toBe(8);
	});

	test("each signal raised before subscription is replayed once to a late consumer", () => {
		const signals = new StreamSignals();
		signals.reset(3);
		signals.stopped(4);
		signals.sessionEnded();
		const seen: string[] = [];
		signals.onReset((code) => seen.push(`reset:${code}`));
		signals.onStopped((code) => seen.push(`stopped:${code}`));
		signals.onSessionEnded(() => seen.push("ended"));
		signals.onReset((code) => seen.push(`again:${code}`));
		signals.onSessionEnded(() => seen.push("ended again"));
		expect(seen).toEqual(["reset:3", "stopped:4", "ended"]);
	});
});
