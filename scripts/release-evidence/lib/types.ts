import type { FRAGMENT_KIND } from "./constants.ts";

export type EvidenceStatus = "passed" | "failed";

/** The run artifact the evidence bytes were downloaded from. */
export type RunArtifact = { id: number; name: string; digest: string };

export type GithubActionsProducer = {
	kind: "github-actions";
	repository: string;
	workflow: string;
	/** The run's workflow file, as the Actions API reports it. */
	workflowPath: string;
	runId: number;
	runAttempt: number;
	url: string;
	headSha: string;
	artifact: RunArtifact;
};

export type LocalProducer = {
	kind: "local";
	description: string;
};

export type Producer = GithubActionsProducer | LocalProducer;

export type BundleFile = { name: string; size: number; sha256: string };

export type ManifestEntry = {
	id: string;
	claimIds: string[];
	asset: string;
	size: number;
	sha256: string;
	commit: string;
	status: EvidenceStatus;
	producer: Producer;
	createdAt: string;
	files: BundleFile[];
};

export type LockedAsset = { name: string; size: number; sha256: string };

/** Written by promote: the release state that was verified. Any later change
 * to the tag or to the evidence assets fails `verify` and the GA gate. */
export type Promotion = {
	tag: string;
	tagCommit: string;
	verifiedAt: string;
	assets: LockedAsset[];
};

export type Manifest = {
	schemaVersion: 1;
	repository: string;
	packageVersion: string | null;
	candidate: { commit: string | null; tag: string | null };
	/** sha256 of docs/release-claims.json at the candidate commit. */
	claimRegistrySha256: string | null;
	promotion: Promotion | null;
	entries: ManifestEntry[];
};

export type Fragment = {
	schemaVersion: 1;
	kind: typeof FRAGMENT_KIND;
	repository: string;
	commit: string;
	tag: string | null;
	entries: ManifestEntry[];
};

export type Claim = {
	id: string;
	surface?: string;
	status: string;
	evidenceIds: string[];
	gaRequired?: boolean;
};

export type ReleaseStatus = {
	schemaVersion: number;
	candidate: { commit: string | null; readiness: "pending" | "ready" };
	claims: Claim[];
	evidence?: unknown;
	[key: string]: unknown;
};
