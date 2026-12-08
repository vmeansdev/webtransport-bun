import { asArray, report } from "./report.ts";
import type {
	Claim,
	EvidenceEntry,
	ReleaseStatus,
	SupportTuple,
} from "./types.ts";

export function checkClaims(
	status: ReleaseStatus,
	evidence: Map<string, EvidenceEntry>,
): Map<string, Claim> {
	const claims = new Map<string, Claim>();
	for (const [index, claim] of asArray<Claim>(
		status.claims,
		"release-status.claims",
	).entries()) {
		const location = `release-status.claims[${index}]`;
		if (!claim || typeof claim !== "object" || !claim.id) {
			report(location, "must have a non-empty id");
			continue;
		}
		if (claims.has(claim.id))
			report(location, `duplicates claim id ${claim.id}`);
		claims.set(claim.id, claim);
		if (!(["native", "wasm", "release"] as const).includes(claim.surface)) {
			report(location, "surface must be native, wasm, or release");
		}
		if (!(["passed", "pending", "failed"] as const).includes(claim.status)) {
			report(location, "status must be passed, pending, or failed");
		}
		if (
			claim.gaRequired !== undefined &&
			typeof claim.gaRequired !== "boolean"
		) {
			report(location, "gaRequired must be a boolean when present");
		}
		const evidenceIds = asArray<string>(
			claim.evidenceIds,
			`${location}.evidenceIds`,
		);
		if (claim.status === "passed" && evidenceIds.length === 0) {
			report(location, "passed status claim has no evidence ID");
		}
		for (const evidenceId of evidenceIds) {
			const entry = evidence.get(evidenceId);
			if (!entry)
				report(location, `references unknown evidence ID ${evidenceId}`);
			else if (!entry.claimIds.includes(claim.id))
				report(
					location,
					`evidence ${evidenceId} is not recorded as evidence for ${claim.id}`,
				);
			else if (claim.status === "passed" && entry.status !== "passed") {
				report(
					location,
					`passed claim references non-passing evidence ${evidenceId}`,
				);
			} else if (
				claim.status === "passed" &&
				entry.commit !== status.candidate?.commit
			) {
				report(
					location,
					`evidence ${evidenceId} commit ${entry.commit} differs from candidate commit ${status.candidate?.commit ?? "<unbound>"}`,
				);
			}
		}
	}
	return claims;
}

export function checkSurfaces(
	status: ReleaseStatus,
	claims: Map<string, Claim>,
): void {
	for (const name of ["native", "wasm"] as const) {
		const surface = status.surfaces?.[name];
		const location = `release-status.surfaces.${name}`;
		if (!surface) {
			report(location, "surface declaration is missing");
			continue;
		}
		if (
			!(["experimental", "candidate", "stable"] as readonly unknown[]).includes(
				surface.stability,
			)
		) {
			report(location, "stability must be experimental, candidate, or stable");
		}
		const required = asArray<string>(
			surface.requiredClaims,
			`${location}.requiredClaims`,
		);
		if (surface.stability === "stable") {
			if (required.length === 0) {
				report(location, `${name} cannot be stable without required gates`);
			}
			for (const claimId of required) {
				const claim = claims.get(claimId);
				if (!claim || claim.surface !== name || claim.status !== "passed") {
					report(
						location,
						`${name} is called stable before required gate ${claimId} passes`,
					);
				}
			}
		}
	}
}

export function supportKey(entry: SupportTuple): string {
	return `${entry.runtime}\u0000${entry.os}\u0000${entry.arch}`;
}

export function checkSupport(
	status: ReleaseStatus,
	evidence: Map<string, EvidenceEntry>,
): void {
	const tested = new Map<string, SupportTuple>();
	for (const [index, entry] of asArray<SupportTuple>(
		status.support?.tested,
		"release-status.support.tested",
	).entries()) {
		const location = `release-status.support.tested[${index}]`;
		if (!entry?.runtime || !entry.os || !entry.arch) {
			report(location, "tested support tuple requires runtime, os, and arch");
			continue;
		}
		const ids = asArray<string>(entry.evidenceIds, `${location}.evidenceIds`);
		if (ids.length === 0) {
			report(location, "tested support tuple has no evidence ID");
			continue;
		}
		if (ids.every((id) => evidence.get(id)?.status === "passed")) {
			tested.set(supportKey(entry), entry);
		} else {
			report(location, "tested support tuple lacks passing evidence");
		}
	}

	for (const [index, entry] of asArray<SupportTuple>(
		status.support?.claimed,
		"release-status.support.claimed",
	).entries()) {
		const location = `release-status.support.claimed[${index}]`;
		if (!entry?.runtime || !entry.os || !entry.arch) {
			report(location, "support claim requires runtime, os, and arch");
			continue;
		}
		if (!tested.has(supportKey(entry))) {
			report(
				location,
				`support table exceeds tested matrix at ${entry.runtime}/${entry.os}/${entry.arch}`,
			);
		}
	}
}
