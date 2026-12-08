export const MANIFEST_RELATIVE_PATH = "docs/release-evidence-manifest.json";
export const STATUS_RELATIVE_PATH = "docs/release-status.json";
export const STATUS_SCHEMA_VERSION = 2;
export const MANIFEST_SCHEMA_VERSION = 1;
export const FRAGMENT_KIND = "release-evidence-fragment";
/** Only these files may differ between the candidate commit and the commit
 * that records its evidence and promotion. */
export const EVIDENCE_RECORD_PATHS = [
	MANIFEST_RELATIVE_PATH,
	STATUS_RELATIVE_PATH,
] as const;

export const SHA40 = /^[0-9a-f]{40}$/;
export const SHA256 = /^[0-9a-f]{64}$/;
export const ENTRY_ID = /^[a-z0-9][a-z0-9.-]{2,119}$/;
export const ASSET_NAME =
	/^evidence-[a-z0-9][a-z0-9.-]{2,119}\.(?:json|tar\.gz)$/;
export const FRAGMENT_ASSET_NAME =
	/^release-evidence-fragment-[A-Za-z0-9.-]{1,100}\.json$/;
export const RELEASE_TAG = /^v\d+\.\d+\.\d+(?:-[0-9A-Za-z.-]+)?$/;
export const REPOSITORY = /^[A-Za-z0-9_.-]+\/[A-Za-z0-9_.-]+$/;
export const CLAIM_ID = /^[a-z0-9][a-z0-9-]*$/;
