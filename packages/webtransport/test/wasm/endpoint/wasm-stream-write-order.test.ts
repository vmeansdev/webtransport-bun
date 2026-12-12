/**
 * A parked wasm stream write tells the endpoint when it last got bytes in, so
 * the endpoint can offer freed send capacity to the writer that has waited
 * longest (EndpointPump, test/wasm/endpoint/wasm-endpoint-pump.test.ts).
 */
import { expect, test } from "bun:test";
import type { WasmTransportManager } from "../../../src/wasm/manager/manager.js";
import { normalizeWasmEndpointOptions } from "../../../src/wasm/options.js";
import { writeAllToWasmStream } from "../../../src/wasm/session/stream-write.js";
import { withTimeout } from "../../helpers/harness.js";

test("a parked write reports when it last got bytes in, not when it parked", async () => {
	const marks: number[] = [];
	const counted: string[] = [];
	const mgr = {
		options: normalizeWasmEndpointOptions({}),
		metrics: {
			recordStreamWrite(_session: unknown, kind: string) {
				counted.push(kind);
			},
		},
		endpoint: {
			waitForProgress(_maxMs: number, since: number) {
				marks.push(since);
				return Promise.resolve();
			},
		},
	} as unknown as WasmTransportManager;
	// Nothing, nothing, 2 bytes, nothing, the last 2 bytes.
	const accepted = [0, 0, 2, 0, 2];
	const before = performance.now();
	let progressAt = 0;
	await withTimeout(
		writeAllToWasmStream(
			mgr,
			1,
			new Uint8Array(4),
			() => {
				const n = accepted.shift() ?? -1;
				if (n > 0 && progressAt === 0) progressAt = performance.now();
				return n;
			},
			() => null,
			() => false,
		),
		1000,
		"write",
	);

	expect(marks).toHaveLength(4);
	expect(counted).toEqual(["wait"]);
	const [start, again, afterProgress, stillWaiting] = marks as [
		number,
		number,
		number,
		number,
	];
	expect(start).toBeGreaterThanOrEqual(before);
	// A writer that keeps getting nothing keeps its first mark, so it is not
	// sent behind writers that parked after it.
	expect(again).toBe(start);
	expect(afterProgress).toBeGreaterThanOrEqual(progressAt);
	expect(afterProgress).toBeGreaterThan(start);
	expect(stillWaiting).toBe(afterProgress);
});
