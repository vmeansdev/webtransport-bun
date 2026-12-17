import { expect, test } from "bun:test";
import { parseRollup, partition, residencyGrowth } from "./linux-residency.ts";

const text =
	"Rss:    200 kB\nLazyFree: 10 kB\nAnonymous: 110 kB\nShared_Clean: 30 kB\nPrivate_Clean: 50 kB\n";
const cold = {
	atMs: 10,
	rss: 200,
	lazyFree: 10,
	anonymous: 110,
	sharedClean: 30,
	privateClean: 50,
};
test("preserves every raw component and charges dirty file pages to residual", () => {
	expect(parseRollup(text, 10)).toEqual(cold);
	expect(partition(cold)).toEqual({
		clean: 80,
		residual: 110,
		charged: 190,
		chargedAnonymous: 100,
	});
	expect(partition({ ...cold, privateClean: 80 })?.clean).toBe(90);
});
test("rejects missing, duplicate, nonfinite and impossible counters", () => {
	for (const line of text.trim().split("\n")) {
		expect(parseRollup(text.replace(line, ""), 10)).toBeUndefined();
		expect(parseRollup(text + line, 10)).toBeUndefined();
	}
	for (const bad of [
		{ rss: NaN },
		{ lazyFree: -1 },
		{ anonymous: Infinity },
		{ rss: 99 },
		{ lazyFree: 111 },
		{ privateClean: 171 },
		{ atMs: 0 },
		{ sharedClean: 0.1 },
	])
		expect(partition({ ...cold, ...bad })).toBeNull();
	expect(residencyGrowth(cold, cold)).toBeNull();
	expect(residencyGrowth(cold, undefined)).toBeNull();
});
test("component decreases never offset growth", () => {
	expect(
		residencyGrowth(cold, { ...cold, atMs: 11, privateClean: 30 }),
	).toEqual({ clean: 0, residual: 20, total: 20, anonymous: 0 });
	expect(
		residencyGrowth(cold, { ...cold, atMs: 11, privateClean: 60 }),
	).toEqual({ clean: 10, residual: 0, total: 10, anonymous: 0 });
});

test("one complete KiB line is required for every raw rollup field", () => {
	expect(parseRollup(text.replace("    ", "\t") + "Pss: 5 kB\n", 10)).toEqual(
		cold,
	);
	expect(
		parseRollup(text.replace("Rss:    ", "Rss:\n "), 10),
		"RSS value cannot cross a line",
	).toBeUndefined();
	expect(
		parseRollup(text + "Anonymous: corrupt kB\n", 10),
		"malformed duplicate cannot hide",
	).toBeUndefined();
	expect(
		parseRollup(text.replace("LazyFree: 10 kB", "LazyFree: 10 kB extra"), 10),
		"reject a valid prefix with trailing text",
	).toBeUndefined();
});
