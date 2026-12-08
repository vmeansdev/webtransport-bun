import { isObject, parsedJson } from "./proof-helpers.ts";
import type { ProofContext } from "./types.ts";

const SEVERITIES = ["P0", "P1", "P2", "P3", "P4"] as const;

/** Release review record: `{schemaVersion: 1, kind: "review", commit,
 * reviewer, scope, verdict: "pass", findings: {P0..P4: 0}}`. */
export function reviewRecord(ctx: ProofContext): string[] {
	const docs = parsedJson(ctx.members).filter(
		(d) =>
			isObject(d.doc) && (d.doc as Record<string, unknown>).kind === "review",
	);
	if (docs.length === 0) return ["no review record (kind=review)"];
	const problems: string[] = [];
	for (const { name, doc } of docs) {
		const r = doc as Record<string, unknown>;
		if (r.schemaVersion !== 1)
			problems.push(`${name}: schemaVersion must be 1`);
		if (r.commit !== ctx.commit)
			problems.push(`${name}: reviewed another commit`);
		if (r.verdict !== "pass") problems.push(`${name}: verdict is not pass`);
		if (typeof r.reviewer !== "string" || r.reviewer.length === 0)
			problems.push(`${name}: no reviewer`);
		if (typeof r.scope !== "string" || r.scope.length === 0)
			problems.push(`${name}: no scope`);
		const findings = isObject(r.findings) ? r.findings : undefined;
		for (const severity of SEVERITIES)
			if (findings?.[severity] !== 0)
				problems.push(`${name}: ${severity} findings are not 0`);
	}
	return problems;
}

/** Final freeze record: `{schemaVersion: 1, kind: "no-change-confirmation",
 * commit, frozenAt, verdict: "pass", changedFilesSinceFreeze: []}`. */
export function noChangeConfirmation(ctx: ProofContext): string[] {
	const docs = parsedJson(ctx.members).filter(
		(d) =>
			isObject(d.doc) &&
			(d.doc as Record<string, unknown>).kind === "no-change-confirmation",
	);
	if (docs.length !== 1)
		return ["expected exactly one no-change-confirmation record"];
	const r = docs[0]?.doc as Record<string, unknown>;
	const problems: string[] = [];
	if (r.schemaVersion !== 1) problems.push("schemaVersion must be 1");
	if (r.commit !== ctx.commit) problems.push("confirms another commit");
	if (r.verdict !== "pass") problems.push("verdict is not pass");
	if (
		!Array.isArray(r.changedFilesSinceFreeze) ||
		r.changedFilesSinceFreeze.length !== 0
	)
		problems.push("files changed since the freeze");
	if (
		typeof r.frozenAt !== "string" ||
		!Number.isFinite(Date.parse(r.frozenAt))
	)
		problems.push("no frozenAt timestamp");
	return problems;
}
