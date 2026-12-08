import { join } from "node:path";
import {
	CLAIM_REGISTRY_RELATIVE_PATH,
	type ClaimRegistry,
} from "../../release-claims.ts";
import { STATUS_RELATIVE_PATH, STATUS_SCHEMA_VERSION } from "./constants.ts";
import { readJsonFile } from "./manifest-io.ts";
import type { LockedAsset, Manifest, ReleaseStatus } from "./types.ts";

// ---------------------------------------------------------------------------
// Verification

export type VerifyOptions = {
	root: string;
	/**
	 * Audit mode only: check assets already on disk instead of downloading
	 * them. A report produced this way has `mode: "local-assets"` and can never
	 * be used to promote.
	 */
	assetsDir?: string;
	/** GA gate: this tag must also point at the candidate commit. */
	gaTag?: string;
	/** Require readiness `ready` and an intact promotion lock. */
	requireReady?: boolean;
	/**
	 * Check the record's integrity (assets, tag, proofs, producers, bindings
	 * that exist) without requiring every GA claim to have passed yet. Used by
	 * the scheduled verification while a candidate is still collecting
	 * evidence.
	 */
	integrityOnly?: boolean;
};

export type VerifyReport = {
	mode: "release" | "local-assets";
	failures: string[];
	warnings: string[];
	commit: string | null;
	tag: string | null;
	verifiedEntries: number;
	/** Every evidence/fragment asset on the release, hashed after download. */
	releaseAssets: LockedAsset[];
};

export function loadStatus(root: string): ReleaseStatus {
	return readJsonFile(join(root, STATUS_RELATIVE_PATH)) as ReleaseStatus;
}

/** Claim-to-evidence binding against the manifest and the pinned registry,
 * without touching assets. GA requirements come from the registry only. */
export function checkClaimBindings(
	status: ReleaseStatus,
	manifest: Manifest,
	registry: ClaimRegistry,
	requireComplete = true,
): string[] {
	const failures: string[] = [];
	const entries = new Map(manifest.entries.map((entry) => [entry.id, entry]));
	const commit = manifest.candidate.commit;
	if (status.schemaVersion !== STATUS_SCHEMA_VERSION)
		failures.push(
			`release-status schemaVersion must be ${STATUS_SCHEMA_VERSION}`,
		);
	if (status.evidence !== undefined)
		failures.push(
			"release-status.evidence is retired; evidence is recorded in the manifest",
		);
	if (status.candidate.commit !== commit)
		failures.push(
			`release-status candidate ${status.candidate.commit ?? "<unbound>"} differs from manifest candidate ${commit ?? "<unbound>"}`,
		);
	const statusIds = status.claims.map((claim) => claim.id).sort();
	const registryIds = registry.claims.map((claim) => claim.id).sort();
	if (JSON.stringify(statusIds) !== JSON.stringify(registryIds))
		failures.push(
			`release-status claims differ from ${CLAIM_REGISTRY_RELATIVE_PATH}`,
		);
	for (const registered of registry.claims) {
		const claim = status.claims.find((c) => c.id === registered.id);
		if (claim && claim.gaRequired !== registered.gaRequired)
			failures.push(
				`claim ${claim.id} gaRequired=${String(claim.gaRequired)} differs from the pinned registry (${registered.gaRequired})`,
			);
		if (!claim) continue;
		const mustPass = registered.gaRequired && requireComplete;
		if (!mustPass && claim.status !== "passed") {
			// Not (yet) required: any evidence it cites must still exist and
			// name it.
			for (const id of claim.evidenceIds ?? []) {
				const entry = entries.get(id);
				if (!entry)
					failures.push(
						`claim ${claim.id} references evidence ${id} missing from the manifest`,
					);
				else if (!entry.claimIds.includes(claim.id))
					failures.push(
						`evidence ${id} is not recorded as evidence for claim ${claim.id}`,
					);
			}
			continue;
		}
		if (claim.status !== "passed") {
			failures.push(`claim ${claim.id} status=${claim.status}`);
			continue;
		}
		if (!claim.evidenceIds?.length) {
			failures.push(`claim ${claim.id} has no evidenceIds`);
			continue;
		}
		let bound = false;
		for (const id of claim.evidenceIds) {
			const entry = entries.get(id);
			if (!entry) {
				failures.push(
					`claim ${claim.id} references evidence ${id} missing from the manifest`,
				);
				continue;
			}
			if (!entry.claimIds.includes(claim.id))
				failures.push(
					`evidence ${id} is not recorded as evidence for claim ${claim.id}`,
				);
			else if (entry.status !== "passed")
				failures.push(`evidence ${id} status=${entry.status}`);
			else if (commit === null || entry.commit !== commit)
				failures.push(
					`evidence ${id} commit ${entry.commit} != candidate ${commit ?? "<unbound>"}`,
				);
			else bound = true;
		}
		if (!bound)
			failures.push(
				`claim ${claim.id} has no passing evidence bound to the candidate`,
			);
	}
	return failures;
}
