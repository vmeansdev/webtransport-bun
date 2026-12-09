import { relative, resolve } from "node:path";
import {
	artifactGlob,
	jobArtifactTemplates,
	parseWorkflow,
	type RegisteredClaim,
	sha256Text,
	templatePattern,
	validateRegistry,
} from "../../release-claims.ts";
import { validateManifest } from "../../release-evidence-lib.ts";
import { CLAIM_REGISTRY_PATH, EVIDENCE_MANIFEST_PATH, ROOT } from "./inputs.ts";
import { readText, report } from "./report.ts";
import type { EvidenceEntry, ReleaseStatus } from "./types.ts";

export function checkEvidence(
	status: ReleaseStatus,
): Map<string, EvidenceEntry> {
	const evidence = new Map<string, EvidenceEntry>();
	const location = relative(ROOT, EVIDENCE_MANIFEST_PATH);
	if (status.evidence !== undefined) {
		report(
			"release-status.evidence",
			"is retired: evidence is recorded in docs/release-evidence-manifest.json and stored as release assets",
		);
	}
	const text = readText(EVIDENCE_MANIFEST_PATH);
	if (text === undefined) return evidence;
	let manifest: unknown;
	try {
		manifest = JSON.parse(text);
	} catch (error) {
		report(
			location,
			`must contain valid JSON: ${error instanceof Error ? error.message : String(error)}`,
		);
		return evidence;
	}
	const errors = validateManifest(manifest);
	for (const error of errors) report(location, error);
	if (errors.length > 0) return evidence;
	const typed = manifest as {
		candidate: { commit: string | null };
		promotion: unknown;
		entries: EvidenceEntry[];
	};
	if (typed.candidate.commit !== (status.candidate?.commit ?? null)) {
		report(
			"release-status.candidate.commit",
			`differs from the evidence manifest candidate ${typed.candidate.commit ?? "<unbound>"}`,
		);
	}
	if (
		(typed.promotion !== null) !==
		(status.candidate?.readiness === "ready")
	) {
		report(
			"release-status.candidate.readiness",
			"ready exactly when the evidence manifest carries a promotion lock (scripts/promote-release-status.ts)",
		);
	}
	for (const entry of typed.entries) evidence.set(entry.id, entry);
	return evidence;
}

/**
 * The claim set and every claim's surface and gaRequired flag are pinned by
 * docs/release-claims.json; release-status.json records progress only and
 * cannot add, drop, or downgrade a gate.
 */
export function checkClaimRegistry(status: ReleaseStatus): void {
	// Messages name the registry by its repository path on every platform.
	const location = "docs/release-claims.json";
	const text = readText(CLAIM_REGISTRY_PATH);
	if (text === undefined) return;
	let registry: unknown;
	try {
		registry = JSON.parse(text);
	} catch (error) {
		report(
			location,
			`must contain valid JSON: ${error instanceof Error ? error.message : String(error)}`,
		);
		return;
	}
	const errors = validateRegistry(registry);
	for (const error of errors) report(location, error);
	if (errors.length > 0) return;
	checkClaimProducers(
		location,
		(registry as { claims: RegisteredClaim[] }).claims,
	);
	const pinned = (
		registry as {
			claims: { id: string; surface: string; gaRequired: boolean }[];
		}
	).claims;
	const claims = Array.isArray(status.claims) ? status.claims : [];
	for (const entry of pinned) {
		const claim = claims.find((c) => c?.id === entry.id);
		if (!claim) {
			report("release-status.claims", `is missing pinned claim ${entry.id}`);
			continue;
		}
		if (claim.gaRequired !== entry.gaRequired)
			report(
				"release-status.claims",
				`${entry.id} gaRequired must be ${entry.gaRequired} as pinned in ${location}`,
			);
		if (claim.surface !== entry.surface)
			report(
				"release-status.claims",
				`${entry.id} surface must be ${entry.surface} as pinned in ${location}`,
			);
	}
	for (const claim of claims) {
		if (claim?.id && !pinned.some((entry) => entry.id === claim.id))
			report(
				"release-status.claims",
				`${claim.id} is not a pinned claim in ${location}`,
			);
	}
}

/**
 * Every registered producer must name a workflow file that exists, at the
 * reviewed content (its sha256), a job that exists in it, and an artifact
 * that job actually uploads; otherwise fetch/verify could never accept the
 * claim's evidence, or would accept it from something nobody reviewed.
 */
export function checkClaimProducers(
	location: string,
	claims: RegisteredClaim[],
): void {
	for (const claim of claims) {
		for (const [index, policy] of (claim.producers ?? []).entries()) {
			const at = `${claim.id} producers[${index}]`;
			const text = readText(resolve(ROOT, policy.workflow));
			if (text === undefined) {
				report(location, `${at}: workflow ${policy.workflow} does not exist`);
				continue;
			}
			const digest = sha256Text(text);
			if (digest !== policy.workflowSha256)
				report(
					location,
					`${at}: ${policy.workflow} changed since it was registered; review it and set workflowSha256 to ${digest}`,
				);
			const jobs = parseWorkflow(text);
			// A sample name the glob accepts, to test against the job's templates.
			const sample = policy.artifact.replaceAll("*", "0");
			let uploads = false;
			for (const id of policy.jobs) {
				const job = jobs[id];
				if (!job) {
					report(location, `${at}: ${policy.workflow} has no job ${id}`);
					continue;
				}
				if (
					jobArtifactTemplates(job).some(
						(template) =>
							templatePattern(template).test(sample) &&
							artifactGlob(policy.artifact).test(sample),
					)
				)
					uploads = true;
			}
			if (!uploads)
				report(
					location,
					`${at}: no ${policy.jobs.join("/")} job in ${policy.workflow} uploads an artifact named like ${policy.artifact}`,
				);
		}
	}
}
