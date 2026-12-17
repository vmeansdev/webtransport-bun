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
	expect(sources.G10.snapshot).toBe("e592058b2890f1688bca2202b9b271cdf23f2e41");
	expect(sources.paced.snapshot).toBe(
		"f097ce8199888bfa70a6d355bf3c791ad68a75ec",
	);
	// These snapshots contain the same historical driver. Neither supplies a separate paced grading contract.
	expect(sources.paced.conductor).toEqual(sources.G10.conductor);
	expect(sources.paced.registration).toEqual(sources.G10.registration);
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
	expect(r.relative).toBeCloseTo(-0.2, 14);
	expect(r.investigate).toBe(false);
	expect(compare("positive", { ...a, value: 0 }, b).relative).toBeNull();
	expect(compare("positive", { ...a, score: "miss" }, b)).toMatchObject({
		investigate: true,
		positivePair: false,
	});
	expect(compare("positive", a, { ...b, score: "miss" }).positivePair).toBe(
		false,
	);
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
	expect(() => compare("diagnostic", { ...a, score: "ungraded" }, b)).toThrow(
		"Wrong scoring class",
	);
	expect(() => compare("diagnostic", a, { ...b, score: "ungraded" })).toThrow(
		"Wrong scoring class",
	);
});
test("reject reused, underdriven, incomplete and mismatched observations", () => {
	for (const [patch, reason] of [
		[{ id: "G2" }, "Unmatched id"],
		[{ arm: "experimental" }, "Unmatched arm"],
		[{ hardware: "0".repeat(64) }, "Unmatched hardware"],
		[{ evidence: a.evidence }, "Reused revision or evidence"],
		[{ product: a.product }, "Reused revision or evidence"],
		[{ generator: "0".repeat(64) }, "Unmatched generator"],
		[{ workload: "0".repeat(64) }, "Unmatched workload"],
		[{ valid: false }, "Invalid scoring unit"],
		[{ value: NaN }, "Invalid scoring unit"],
		[{ submitted: 89 }, "Invalid traffic or underdrive"],
		[{ submitted: 101 }, "Invalid traffic or underdrive"],
		[{ scheduled: 99 }, "Unmatched scheduled"],
		[{ minimumOffer: 0.5 }, "Unmatched minimumOffer"],
		[{ evidence: "" }, "Missing provenance"],
	] as const) {
		expect(() => compare("positive", a, { ...b, ...patch })).toThrow(reason);
		expect(() => compare("positive", { ...b, ...patch }, a)).toThrow(reason);
	}
});
