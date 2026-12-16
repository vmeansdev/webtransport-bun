import { expect, test } from "bun:test";
import { compare, type Unit } from "../tools/capacity/comparison.ts";
import { verifyBlob } from "../tools/capacity/recover.ts";
import sources from "../tools/capacity/sources.json";

const a: Unit = {
	id: "G1",
	product: "a".repeat(40),
	hardware: "1".repeat(64),
	workload: "2".repeat(64),
	generator: "3".repeat(64),
	evidence: "4".repeat(64),
	arm: "registered",
	valid: true,
	scheduled: 100,
	submitted: 90,
	minimumOffer: 0.9,
	value: 5,
	score: "pass",
};
const b: Unit = {
	...a,
	product: "b".repeat(40),
	evidence: "5".repeat(64),
	value: 4,
};
test("archive includes each workload family and separate paced conductor", () => {
	expect(Object.keys(sources).sort()).toEqual(
		[...Array.from({ length: 11 }, (_, i) => `G${i + 1}`), "paced"].sort(),
	);
	expect(sources.paced.snapshot).not.toBe(sources.G10.snapshot);
	const hash =
		"ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
	verifyBlob(Buffer.from("abc"), hash, "registration");
	expect(() => verifyBlob(Buffer.from("abd"), hash, "registration")).toThrow(
		"Digest mismatch",
	);
});
test("match original scoring units and preserve signed changes", () => {
	const r = compare("positive", a, b);
	expect(r.positivePair).toBe(true);
	expect(r.change).toBe(-1);
	expect(r.relative).toBeCloseTo(-0.2);
	expect(compare("positive", a, { ...b, score: "miss" }).investigate).toBe(
		true,
	);
});
test("expected misses and observations cannot pass a capacity gate", () => {
	const miss = { ...a, score: "miss" as const };
	expect(compare("boundary", miss, { ...b, score: "miss" })).toMatchObject({
		investigate: false,
		positivePair: false,
	});
	expect(compare("boundary", miss, b)).toMatchObject({
		investigate: true,
		positivePair: false,
	});
	expect(
		compare(
			"diagnostic",
			{ ...a, score: "ungraded" },
			{ ...b, score: "ungraded" },
		).positivePair,
	).toBe(false);
	expect(() => compare("diagnostic", a, b)).toThrow("Wrong scoring class");
});
test("reject reused, underdriven, incomplete and mismatched observations", () => {
	for (const patch of [
		{ arm: "experimental" },
		{ hardware: "0".repeat(64) },
		{ evidence: a.evidence },
		{ product: a.product },
		{ generator: "0".repeat(64) },
		{ workload: "0".repeat(64) },
		{ valid: false },
		{ value: NaN },
		{ submitted: 89 },
		{ submitted: 101 },
		{ minimumOffer: 0.5 },
		{ evidence: "" },
	]) {
		expect(() => compare("positive", a, { ...b, ...patch })).toThrow();
	}
});
