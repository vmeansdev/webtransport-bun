/**
 * Release evidence lives outside the repository: every evidence file is a
 * GitHub Release asset of the candidate pre-release, and the only evidence-like
 * thing committed is `docs/release-evidence-manifest.json`, a checksum manifest
 * that binds each asset (name, size, sha256, producer) to the candidate commit
 * and to the `docs/release-status.json` claims it supports.
 *
 * This module holds everything the CLI (`scripts/release-evidence.ts`), the
 * promotion gate (`scripts/promote-release-status.ts`) and the documentation
 * truth check share: the manifest contract, privacy scrubbing, the
 * deterministic bundle format, and the asset verifier. Network access only
 * happens through the `gh` runner, which tests replace with a fake.
 */
import { resolve } from "node:path";

export const DEFAULT_ROOT = resolve(import.meta.dir, "..");

export {
	entryAssetProblems,
	fragmentAssetProblems,
} from "./release-evidence/lib/asset-problems.ts";
export type { BundleMember } from "./release-evidence/lib/bundle.ts";
export {
	createTar,
	createTarGz,
	isSafeMemberName,
	readTarGz,
	sha256Hex,
} from "./release-evidence/lib/bundle.ts";
export {
	loadWorkingRegistry,
	registryPath,
	registryTextAt,
} from "./release-evidence/lib/claim-registry.ts";
export {
	ASSET_NAME,
	CLAIM_ID,
	ENTRY_ID,
	EVIDENCE_RECORD_PATHS,
	FRAGMENT_ASSET_NAME,
	FRAGMENT_KIND,
	MANIFEST_RELATIVE_PATH,
	MANIFEST_SCHEMA_VERSION,
	RELEASE_TAG,
	REPOSITORY,
	SHA40,
	SHA256,
	STATUS_RELATIVE_PATH,
	STATUS_SCHEMA_VERSION,
} from "./release-evidence/lib/constants.ts";
export type {
	CommandResult,
	ReleaseAsset,
	ReleaseView,
} from "./release-evidence/lib/gh-git.ts";
export {
	ghCommand,
	ghJson,
	packageVersionAt,
	remoteTagCommit,
	runGh,
	runGit,
	viewRelease,
} from "./release-evidence/lib/gh-git.ts";
export type { InspectTarget } from "./release-evidence/lib/inspect.ts";
export {
	artifactCommit,
	artifactSemanticFailures,
	assetMembers,
	inspectMembers,
} from "./release-evidence/lib/inspect.ts";
export {
	emptyManifest,
	loadManifest,
	mergeEntries,
	readJsonFile,
	serializeManifest,
	writeFileAtomic,
	writeManifest,
} from "./release-evidence/lib/manifest-io.ts";
export {
	baseVersion,
	tagMatchesVersion,
} from "./release-evidence/lib/release-version.ts";
export type { ListedArtifact } from "./release-evidence/lib/run-lookup.ts";
export {
	fileTextAt,
	listRunArtifacts,
	producerPolicyFailures,
	runSourceProblem,
	runWorkflowPath,
} from "./release-evidence/lib/run-lookup.ts";
export type {
	ScrubOptions,
	ScrubResult,
} from "./release-evidence/lib/scrub.ts";
export { collectInputs, scrubFile } from "./release-evidence/lib/scrub.ts";
export type {
	BundleFile,
	Claim,
	EvidenceStatus,
	Fragment,
	GithubActionsProducer,
	LocalProducer,
	LockedAsset,
	Manifest,
	ManifestEntry,
	Producer,
	Promotion,
	ReleaseStatus,
	RunArtifact,
} from "./release-evidence/lib/types.ts";
export { validateEntry } from "./release-evidence/lib/validate-entry.ts";
export {
	validateFragment,
	validateManifest,
} from "./release-evidence/lib/validate-manifest.ts";
export { verifyRelease } from "./release-evidence/lib/verify.ts";
export type {
	VerifyOptions,
	VerifyReport,
} from "./release-evidence/lib/verify-claims.ts";
export {
	checkClaimBindings,
	loadStatus,
} from "./release-evidence/lib/verify-claims.ts";
