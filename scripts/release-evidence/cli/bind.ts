import { writeFileSync } from "node:fs";
import { join } from "node:path";
import { registrySha256 } from "../../release-claims.ts";
import {
	loadManifest,
	packageVersionAt,
	RELEASE_TAG,
	type ReleaseStatus,
	readJsonFile,
	registryTextAt,
	SHA40,
	STATUS_RELATIVE_PATH,
	tagMatchesVersion,
	writeManifest,
} from "../../release-evidence-lib.ts";
import {
	type Args,
	log,
	manifestPath,
	one,
	required,
	rootOf,
	UsageError,
} from "./args.ts";

// --------------------------------------------------------------------------- bind

export function bind(args: Args): void {
	const root = rootOf(args);
	const path = manifestPath(root);
	const manifest = loadManifest(path);
	const commit = required(args, "--commit");
	const tag = required(args, "--tag");
	if (!SHA40.test(commit))
		throw new UsageError("--commit must be a 40-character commit");
	if (!RELEASE_TAG.test(tag))
		throw new UsageError("--tag must look like v1.0.0-rc.2");
	const packageVersion =
		one(args, "--package-version") ?? packageVersionAt(root, commit);
	if (!tag.includes("-"))
		throw new UsageError(
			"--tag must be the candidate pre-release tag (vX.Y.Z-rc.N); the GA tag is checked with verify --ga-tag",
		);
	if (!tagMatchesVersion(tag, packageVersion))
		throw new Error(
			`tag ${tag} does not name the candidate package version ${packageVersion}`,
		);
	// The gate set is whatever the candidate commit pinned.
	const claimRegistrySha256 = registrySha256(registryTextAt(root, commit));
	const rebinding =
		manifest.candidate.commit !== null && manifest.candidate.commit !== commit;
	if (rebinding && manifest.entries.length > 0 && !args.flags.has("--reset"))
		throw new Error(
			`manifest holds ${manifest.entries.length} entries for ${manifest.candidate.commit}; pass --reset to drop them and bind a new candidate`,
		);
	const dropping = rebinding || args.flags.has("--reset");
	if (dropping) manifest.entries = [];
	manifest.candidate = { commit, tag };
	manifest.packageVersion = packageVersion;
	manifest.claimRegistrySha256 = claimRegistrySha256;
	manifest.promotion = null;
	// release-status.json names the same candidate; a new candidate starts
	// every claim over, because no evidence carries across commits.
	const statusPath = join(root, STATUS_RELATIVE_PATH);
	const status = readJsonFile(statusPath) as ReleaseStatus;
	status.candidate = { commit, readiness: "pending" };
	if (dropping)
		for (const claim of status.claims) {
			claim.status = "pending";
			claim.evidenceIds = [];
		}
	writeManifest(path, manifest);
	writeFileSync(statusPath, `${JSON.stringify(status, null, "\t")}\n`);
	log(
		`bound candidate ${commit} (${tag}, package ${packageVersion})${dropping ? "; claims reset to pending" : ""}`,
	);
}
