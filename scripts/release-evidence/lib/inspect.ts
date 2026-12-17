import {
	CLAIM_REGISTRY_RELATIVE_PATH,
	type ClaimRegistry,
	validateClaimProof,
} from "../../release-claims.ts";
import { contentProblems } from "../../release-evidence-content.ts";
import { type BundleMember, readTarGz } from "./bundle.ts";
import { isObject } from "./manifest-shape.ts";
import { scrubFile } from "./scrub.ts";
import type { EvidenceStatus, ManifestEntry, Producer } from "./types.ts";

// ---------------------------------------------------------------------------
// Evidence content semantics

export function artifactCommit(value: unknown): string | undefined {
	if (!isObject(value)) return undefined;
	for (const key of ["commit", "sourceCommit", "candidateCommit"]) {
		if (typeof value[key] === "string") return value[key] as string;
	}
	return undefined;
}

/**
 * Semantic checks on an evidence document's own body. Commit identity alone
 * proves binding, not outcome: a "passed" entry whose recorded run failed
 * (nonzero exit, failed status, failed coverage module) is a false-green.
 */
export function artifactSemanticFailures(value: unknown): string[] {
	if (!isObject(value)) return [];
	const failures: string[] = [];
	if (typeof value.exitCode === "number" && value.exitCode !== 0)
		failures.push(`artifact records exitCode ${value.exitCode}`);
	if (typeof value.status === "string" && value.status !== "passed")
		failures.push(`artifact records status ${JSON.stringify(value.status)}`);
	if (value.passed === false) failures.push("artifact records passed=false");
	for (const surface of ["native", "wasm"]) {
		const modules = value[surface];
		if (!Array.isArray(modules)) continue;
		for (const module of modules) {
			if (isObject(module) && module.pass === false)
				failures.push(
					`coverage module ${String(module.module ?? "<unnamed>")} recorded pass=false`,
				);
		}
	}
	if (Array.isArray(value.runs)) {
		value.runs.forEach((run, index) => {
			if (
				isObject(run) &&
				typeof run.exitCode === "number" &&
				run.exitCode !== 0
			)
				failures.push(`artifact run[${index}] records a nonzero exitCode`);
		});
	}
	return failures;
}

/** Unpack an asset into its members (a `.json` asset is its own single member). */
export function assetMembers(
	entry: Pick<ManifestEntry, "asset" | "files">,
	data: Uint8Array,
): BundleMember[] {
	if (entry.asset.endsWith(".tar.gz")) return readTarGz(data);
	return [{ name: entry.files[0]?.name ?? entry.asset, data }];
}

export type InspectTarget = {
	tag?: string | null;
	commit: string;
	status: EvidenceStatus;
	claimIds: string[];
	producer: Producer;
};

/** Content-level checks shared by package (before upload) and verify (after
 * download): privacy backstop, recorded outcome, recorded commit, and -- for
 * a passed entry -- the registered positive proof of every claim it names. */
export function inspectMembers(
	members: BundleMember[],
	target: InspectTarget,
	registry: ClaimRegistry,
	root: string,
): string[] {
	const problems: string[] = [];
	for (const member of members) {
		const recheck = scrubFile(member.name, member.data, {
			repoRoots: [],
			redactHostPaths: false,
			forbiddenLiterals: [],
		});
		if (!recheck.ok) problems.push(...recheck.problems);
		if (!member.name.endsWith(".json")) continue;
		let document: unknown;
		try {
			document = JSON.parse(new TextDecoder().decode(member.data));
		} catch {
			continue; // already reported by the privacy recheck
		}
		const recorded = artifactCommit(document);
		if (recorded !== undefined && recorded !== target.commit)
			problems.push(
				`${member.name}: records commit ${recorded}, not ${target.commit}`,
			);
		if (target.status === "passed")
			for (const failure of artifactSemanticFailures(document))
				problems.push(`${member.name}: ${failure}`);
	}
	// Content is allowlisted whatever the recorded outcome: a failed entry is
	// published too, so it may only contain what its proof kind declares.
	const contentRefused = new Set<string>();
	for (const claimId of target.claimIds) {
		const claim = registry.claims.find((c) => c.id === claimId);
		if (!claim) continue;
		for (const problem of contentProblems(members, claim.proof.files)) {
			contentRefused.add(claimId);
			problems.push(`${claimId} content: ${problem}`);
		}
	}
	if (target.status !== "passed") return problems;
	for (const claimId of target.claimIds) {
		if (contentRefused.has(claimId)) continue;
		const claim = registry.claims.find((c) => c.id === claimId);
		if (!claim) {
			problems.push(
				`claim ${claimId} is not in ${CLAIM_REGISTRY_RELATIVE_PATH}`,
			);
			continue;
		}
		for (const problem of validateClaimProof(claim, {
			commit: target.commit,
			tag: target.tag,
			producerKind: target.producer.kind,
			producer: target.producer,
			members,
			root,
		}))
			problems.push(`${claimId} proof: ${problem}`);
	}
	return problems;
}
