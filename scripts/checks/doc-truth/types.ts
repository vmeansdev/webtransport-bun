import type { ManifestEntry } from "../../release-evidence-lib.ts";

export type ClaimStatus = "passed" | "pending" | "failed";
export type Stability = "experimental" | "candidate" | "stable";

/** Evidence is recorded in docs/release-evidence-manifest.json; the files
 * themselves are GitHub Release assets of the candidate pre-release and are
 * verified (downloaded and hashed) by scripts/release-evidence.ts verify. */
export type EvidenceEntry = ManifestEntry;

export type Claim = {
	id: string;
	surface: "native" | "wasm" | "release";
	status: ClaimStatus;
	evidenceIds: string[];
	/** When false, claim is tracked but does not block readiness=ready. Default true. */
	gaRequired?: boolean;
};

export type Surface = {
	stability: Stability;
	requiredClaims: string[];
};

export type SupportTuple = {
	runtime: string;
	os: string;
	arch: string;
	evidenceIds?: string[];
};

export type ReleaseStatus = {
	schemaVersion: number;
	candidate: { commit: string | null; readiness: "pending" | "ready" };
	evidence?: unknown;
	claims: Claim[];
	surfaces: { native: Surface; wasm: Surface };
	support: { claimed: SupportTuple[]; tested: SupportTuple[] };
};
