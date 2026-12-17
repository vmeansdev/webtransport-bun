import { createHash } from "node:crypto";
import { spawnSync } from "node:child_process";
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { basename, join } from "node:path";

import { fuzzReportProblems } from "./fuzz-proof.ts";
import {
	isObject,
	parsedJson,
	positiveInt,
	requireProvenance,
} from "./proof-helpers.ts";
import type { ProofContext, ProofSpec } from "./types.ts";

export function fuzzReleaseSmoke(ctx: ProofContext): string[] {
	const docs = parsedJson(ctx.members).filter(
		(d) => basename(d.name) === "release-smoke.json",
	);
	if (docs.length !== 1) return ["expected exactly one release-smoke.json"];
	return [
		...requireProvenance(ctx, "the fuzz release smoke"),
		...fuzzReportProblems(docs[0]?.doc),
	];
}

/** Re-runs the real floor gate (scripts/check-llvm-cov-floors.py) over the
 * bundled reports instead of trusting a recorded verdict. */
export function llvmCovFloors(ctx: ProofContext): string[] {
	const problems = requireProvenance(ctx, "the coverage report");
	const find = (file: string) =>
		ctx.members.filter((m) => basename(m.name) === file);
	const needed = {
		"native-coverage.json": "coverage/native-coverage.json",
		"wasm-coverage.json": "coverage/wasm-coverage.json",
		"lcov.info": "coverage/bun/lcov.info",
	} as const;
	const work = mkdtempSync(join(tmpdir(), "release-claims-coverage-"));
	try {
		for (const [file, target] of Object.entries(needed)) {
			const found = find(file);
			if (found.length !== 1) {
				problems.push(`expected exactly one ${file}`);
				continue;
			}
			const path = join(work, target);
			mkdirSync(join(path, ".."), { recursive: true });
			writeFileSync(path, found[0]?.data as Uint8Array);
		}
		if (problems.length > 0) return problems;
		const python = process.platform === "win32" ? "python" : "python3";
		const result = spawnSync(
			python,
			[join(ctx.root, "scripts", "check-llvm-cov-floors.py")],
			{ cwd: work, encoding: "utf8" },
		);
		if (result.error)
			problems.push(
				`coverage floor gate could not run: ${result.error.message}`,
			);
		else if (result.status !== 0)
			problems.push(
				`coverage floor gate failed: ${(result.stdout || result.stderr).trim().split("\n")[0] ?? ""}`,
			);
	} finally {
		rmSync(work, { recursive: true, force: true });
	}
	return problems;
}

export function distributedScale(
	ctx: ProofContext,
	spec: Extract<ProofSpec, { kind: "distributed-scale" }>,
): string[] {
	const docs = parsedJson(ctx.members).filter(
		(d) =>
			isObject(d.doc) &&
			"promotable" in (d.doc as object) &&
			isObject((d.doc as Record<string, unknown>).summary),
	);
	if (docs.length !== 1)
		return ["expected exactly one distributed-scale artifact"];
	const doc = docs[0]?.doc as Record<string, unknown>;
	const summary = doc.summary as Record<string, unknown>;
	const source = isObject(doc.source) ? doc.source : {};
	const problems: string[] = [];
	if (doc.promotable !== true) problems.push("artifact is not promotable");
	if (doc.acknowledgedReviewRequired !== false)
		problems.push("artifact acknowledges review-required diagnostics");
	if (source.sha !== ctx.commit)
		problems.push("artifact source.sha is not the candidate");
	if (!Array.isArray(summary.failures) || summary.failures.length !== 0)
		problems.push("summary records failures");
	if (
		!Array.isArray(summary.reviewRequired) ||
		summary.reviewRequired.length !== 0
	)
		problems.push("summary records review-required diagnostics");
	if (
		typeof summary.totalOkSessions !== "number" ||
		summary.totalOkSessions < spec.minSessions
	)
		problems.push(`summary.totalOkSessions is below ${spec.minSessions}`);
	return problems;
}

export function npmPublishIdentity(ctx: ProofContext): string[] {
	const docs = parsedJson(ctx.members).filter(
		(d) => basename(d.name) === "candidate-identity.json",
	);
	if (docs.length !== 1)
		return ["expected exactly one candidate-identity.json"];
	const doc = docs[0]?.doc;
	if (!isObject(doc)) return ["candidate-identity.json is not an object"];
	const problems: string[] = [];
	if (doc.schemaVersion !== 1)
		problems.push("candidate-identity.json schemaVersion must be 1");
	if (doc.candidateCommit !== ctx.commit)
		problems.push("candidate-identity.json is bound to another commit");
	const producer = ctx.producer;
	if (!ctx.tag || doc.tag !== ctx.tag)
		problems.push("candidate-identity.json tag does not match the candidate");
	if (producer?.kind !== "github-actions")
		problems.push("candidate-identity.json requires a release producer");
	else {
		if (doc.repository !== producer.repository)
			problems.push("candidate-identity.json repository mismatch");
		if (doc.releaseRunId !== producer.runId)
			problems.push("candidate-identity.json release run mismatch");
		if (doc.releaseRunAttempt !== producer.runAttempt)
			problems.push("candidate-identity.json release attempt mismatch");
		if (producer.artifact.name !== `npm-publish-input-${producer.runAttempt}`)
			problems.push("candidate-identity.json artifact attempt mismatch");
		if (
			doc.workflowPath !== producer.workflowPath ||
			producer.headSha !== ctx.commit
		)
			problems.push("candidate-identity.json release source mismatch");
	}
	if (doc.workflowPath !== ".github/workflows/release.yml")
		problems.push(
			"candidate-identity.json was not produced by the release workflow",
		);
	if (!positiveInt(doc.releaseRunId) || !positiveInt(doc.releaseRunAttempt))
		problems.push("candidate-identity.json has no release run identity");
	if (
		typeof doc.tarballSha256 !== "string" ||
		!/^[0-9a-f]{64}$/.test(doc.tarballSha256)
	)
		problems.push("candidate-identity.json has no tarball digest");
	if (
		typeof doc.tag !== "string" ||
		!/^v\d+\.\d+\.\d+(?:-[0-9A-Za-z][0-9A-Za-z.-]*)?$/.test(doc.tag)
	)
		problems.push("candidate-identity.json has no release tag");
	// The published version is stamped from the tag at build time.
	else if (doc.packageVersion !== doc.tag.slice(1))
		problems.push(
			"candidate-identity.json packageVersion is not the version stamped from its tag",
		);
	return problems;
}

// Match the producer's canonical JSON without importing its native addon.
function canonicalSoakValue(value: unknown): unknown {
	if (Array.isArray(value)) return value.map(canonicalSoakValue);
	if (!isObject(value)) return value;
	return Object.fromEntries(
		Object.keys(value)
			.sort((a, b) => a.localeCompare(b))
			.map((key) => [key, canonicalSoakValue(value[key])]),
	);
}

export function soakAggregate(
	ctx: ProofContext,
	spec: Extract<ProofSpec, { kind: "soak-aggregate" }>,
): string[] {
	const docs = parsedJson(ctx.members).filter(
		(d) =>
			isObject(d.doc) &&
			(d.doc as Record<string, unknown>).mode === "aggregate",
	);
	if (docs.length !== 1)
		return ["expected exactly one soak aggregate (mode=aggregate)"];
	const doc = docs[0]?.doc as Record<string, unknown>;
	const problems: string[] = [];
	if (doc.status !== "pass") problems.push("aggregate status is not pass");
	if (doc.candidateCommit !== ctx.commit)
		problems.push("aggregate candidateCommit is not the candidate");
	if (
		!positiveInt(doc.segmentCount) ||
		doc.segmentCount !== doc.expectedSegmentCount
	)
		problems.push("aggregate segment count is incomplete");
	const segments = Array.isArray(doc.segments) ? doc.segments : [];
	if (
		segments.length !== doc.segmentCount ||
		segments.some((s) => !isObject(s) || s.status !== "pass")
	)
		problems.push("aggregate lists a missing or failed segment");
	if (!isObject(doc.source) || doc.source.head !== ctx.commit)
		problems.push("aggregate source head differs from candidate");
	else if (doc.source.dirty !== false)
		problems.push("aggregate source tree is dirty");
	const seconds = spec.hours * 3600;
	const count =
		doc.runnerType === "self-hosted"
			? 1
			: doc.runnerType === "github-hosted"
				? seconds / 17280
				: 0;
	if (!count || count !== doc.segmentCount)
		problems.push("unexpected soak runner or campaign geometry");
	// The producer sums configured integer durations. Wall time is independently
	// measured and still allows the existing 2% rounding tolerance per segment.
	if (doc.totalDurationSeconds !== seconds)
		problems.push("aggregate configured duration differs from claim");
	const maxGap = isObject(doc.thresholds) ? doc.thresholds.maxGapMs : null;
	if (
		typeof maxGap !== "number" ||
		!Number.isSafeInteger(maxGap) ||
		maxGap < 0 ||
		maxGap > 300000
	)
		problems.push("invalid campaign gap policy");
	let previousEnd = 0;
	for (const [offset, segment] of segments.entries()) {
		if (!isObject(segment)) continue;
		const { startedAtMs: start, endedAtMs: end } = segment;
		const file = `soak-segment-${String(offset + 1).padStart(2, "0")}-of-${String(count).padStart(2, "0")}.json`;
		if (segment.index !== offset + 1 || segment.file !== file)
			problems.push("aggregate segment position or filename differs");
		if (
			!positiveInt(start) ||
			!positiveInt(end) ||
			end - start < (seconds / count) * 980
		)
			problems.push("insufficient measured segment duration");
		else {
			if (
				offset > 0 &&
				typeof maxGap === "number" &&
				(start < previousEnd - 5000 || start > previousEnd + maxGap)
			)
				problems.push("aggregate segment gap or overlap exceeds policy");
			previousEnd = end;
		}
	}
	if (!positiveInt(doc.datagramsSent))
		problems.push("aggregate sent no datagrams");
	else if (
		typeof doc.datagramsReceived !== "number" ||
		!Number.isSafeInteger(doc.datagramsReceived) ||
		doc.datagramsReceived < 0 ||
		doc.datagramsReceived > doc.datagramsSent
	)
		problems.push("invalid aggregate datagram count");
	else if (doc.deliveryRatio !== doc.datagramsReceived / doc.datagramsSent)
		problems.push("aggregate delivery ratio differs from counters");
	const { aggregateHash, ...payload } = doc;
	const digest = createHash("sha256")
		.update(JSON.stringify(canonicalSoakValue(payload)))
		.digest("hex");
	if (aggregateHash !== digest) problems.push("aggregate hash mismatch");
	return problems;
}
