/** Compare complete scoring units. The registered grader owns aggregation
 * within a unit. This report never authorizes promotion. */
export type Kind = "positive" | "boundary" | "diagnostic";
export type Unit = {
	id: string;
	product: string;
	hardware: string;
	workload: string;
	generator: string;
	arm: string;
	evidence: string;
	score: "pass" | "miss" | "ungraded";
	valid: boolean;
	scheduled: number;
	submitted: number;
	minimumOffer: number;
	value: number;
};
export function compare(kind: Kind, a: Unit, b: Unit) {
	if (!["positive", "boundary", "diagnostic"].includes(kind))
		throw Error("Unknown historical class");
	for (const u of [a, b]) {
		if (
			![u.product].every(
				(x) => typeof x === "string" && /^[a-f0-9]{40}$/.test(x),
			) ||
			![u.hardware, u.workload, u.generator, u.evidence].every(
				(x) => typeof x === "string" && /^[a-f0-9]{64}$/.test(x),
			)
		)
			throw Error("Missing provenance");
		if (
			!u.id?.trim() ||
			!u.arm?.trim() ||
			u.valid !== true ||
			!Number.isFinite(u.value) ||
			u.value < 0
		)
			throw Error("Invalid scoring unit");
		if (
			!Number.isSafeInteger(u.scheduled) ||
			u.scheduled <= 0 ||
			!Number.isSafeInteger(u.submitted) ||
			u.submitted < 0 ||
			u.submitted > u.scheduled ||
			!Number.isFinite(u.minimumOffer) ||
			u.minimumOffer <= 0 ||
			u.minimumOffer > 1 ||
			u.submitted / u.scheduled < u.minimumOffer
		)
			throw Error("Invalid traffic or underdrive");
		if (
			kind === "diagnostic"
				? u.score !== "ungraded"
				: !["pass", "miss"].includes(u.score)
		)
			throw Error("Wrong scoring class");
	}
	if (a.product === b.product || a.evidence === b.evidence)
		throw Error("Reused revision or evidence");
	for (const key of [
		"id",
		"arm",
		"hardware",
		"workload",
		"generator",
		"scheduled",
		"minimumOffer",
	] as const) {
		if (a[key] !== b[key]) throw Error(`Unmatched ${key}`);
	}
	const expected =
		kind === "positive" ? "pass" : kind === "boundary" ? "miss" : "ungraded";
	return {
		change: b.value - a.value,
		relative: a.value === 0 ? null : b.value / a.value - 1,
		expected,
		investigate: a.score !== expected || b.score !== expected,
		positivePair:
			kind === "positive" && a.score === "pass" && b.score === "pass",
	};
}
