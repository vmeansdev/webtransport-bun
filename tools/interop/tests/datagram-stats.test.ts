import { expect, test } from "bun:test";
import { isDatagramStats } from "../datagram-stats.js";

test("datagram stats allow omitted counters", () => {
	expect(isDatagramStats({})).toBe(true);
	expect(isDatagramStats({ lostOutgoing: 0 })).toBe(true);
});

test("missing and non-dictionary datagram stats fail validation", () => {
	for (const value of [undefined, null, 0, "stats", false, []]) {
		expect(isDatagramStats(value)).toBe(false);
	}
});
