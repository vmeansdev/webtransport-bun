import { existsSync, mkdtempSync, readFileSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import {
	CLAIM_REGISTRY_RELATIVE_PATH,
	type ClaimRegistry,
	parseRegistry,
	registrySha256,
} from "../../release-claims.ts";
import { entryAssetProblems, fragmentAssetProblems } from "./asset-problems.ts";
import { sha256Hex } from "./bundle.ts";
import { registryPath, registryTextAt } from "./claim-registry.ts";
import {
	ASSET_NAME,
	FRAGMENT_ASSET_NAME,
	MANIFEST_RELATIVE_PATH,
} from "./constants.ts";
import {
	packageVersionAt,
	type ReleaseView,
	remoteTagCommit,
	viewRelease,
} from "./gh-git.ts";
import { loadManifest } from "./manifest-io.ts";
import { downloadAsset, producerFailures } from "./producer-recheck.ts";
import { baseVersion, tagMatchesVersion } from "./release-version.ts";
import type { RunView } from "./run-lookup.ts";
import type { LockedAsset, Manifest, ReleaseStatus } from "./types.ts";
import {
	checkClaimBindings,
	loadStatus,
	type VerifyOptions,
	type VerifyReport,
} from "./verify-claims.ts";

/**
 * Full release verification: manifest contract, pinned claim registry,
 * candidate identity (tag -> commit, package version, optional GA tag), every
 * asset downloaded from the release and checked against its recorded size,
 * sha256 and file list, the content and positive-proof checks, the producing
 * runs, the claim bindings, and -- once promoted -- the promotion lock.
 */
export function verifyRelease(options: VerifyOptions): VerifyReport {
	const failures: string[] = [];
	const warnings: string[] = [];
	const releaseAssets: LockedAsset[] = [];
	const mode = options.assetsDir ? "local-assets" : "release";
	let verified = 0;
	let commit: string | null = null;
	let tag: string | null = null;
	const report = (): VerifyReport => ({
		mode,
		failures,
		warnings,
		commit,
		tag,
		verifiedEntries: verified,
		releaseAssets,
	});
	let manifest: Manifest;
	try {
		manifest = loadManifest(join(options.root, MANIFEST_RELATIVE_PATH));
	} catch (error) {
		failures.push(error instanceof Error ? error.message : String(error));
		return report();
	}
	commit = manifest.candidate.commit;
	tag = manifest.candidate.tag;
	if (commit === null || tag === null || manifest.packageVersion === null) {
		failures.push(
			"manifest has no bound candidate (run release-evidence.ts bind)",
		);
		return report();
	}
	if (mode === "local-assets")
		warnings.push(
			"audit mode: assets were read from disk, not downloaded from the release",
		);
	const repo = manifest.repository;

	let registry: ClaimRegistry | undefined;
	try {
		const text = registryTextAt(options.root, commit);
		if (registrySha256(text) !== manifest.claimRegistrySha256)
			failures.push(
				"claim registry at the candidate differs from the one the manifest bound",
			);
		if (readFileSync(registryPath(options.root), "utf8") !== text)
			failures.push(
				`${CLAIM_REGISTRY_RELATIVE_PATH} changed since the candidate; the gate set is pinned by the candidate`,
			);
		registry = parseRegistry(text);
	} catch (error) {
		failures.push(error instanceof Error ? error.message : String(error));
	}

	try {
		const version = packageVersionAt(options.root, commit);
		if (version !== manifest.packageVersion)
			failures.push(
				`manifest packageVersion ${manifest.packageVersion} != candidate package.json ${version}`,
			);
		if (!tagMatchesVersion(tag, version))
			failures.push(
				`candidate tag ${tag} does not name the candidate package version ${version}`,
			);
		if (
			options.gaTag !== undefined &&
			options.gaTag !== `v${baseVersion(version)}`
		)
			failures.push(`GA tag ${options.gaTag} is not v${baseVersion(version)}`);
	} catch (error) {
		failures.push(error instanceof Error ? error.message : String(error));
	}

	let release: ReleaseView | undefined;
	let tagCommit: string | undefined;
	try {
		tagCommit = remoteTagCommit(repo, tag, options.root);
		if (tagCommit !== commit)
			failures.push(
				`tag ${tag} points to ${tagCommit}, not the candidate ${commit}`,
			);
		if (options.gaTag !== undefined) {
			const gaCommit = remoteTagCommit(repo, options.gaTag, options.root);
			if (gaCommit !== commit)
				failures.push(
					`GA tag ${options.gaTag} points to ${gaCommit}, not the candidate ${commit}`,
				);
		}
		release = viewRelease(repo, tag, options.root);
		if (!release) failures.push(`release ${tag} does not exist`);
		else {
			if (tag.includes("-") && !release.isPrerelease)
				failures.push(`release ${tag} must be a pre-release`);
			if (release.isDraft) warnings.push(`release ${tag} is still a draft`);
		}
	} catch (error) {
		failures.push(error instanceof Error ? error.message : String(error));
	}

	const workDir =
		options.assetsDir ?? mkdtempSync(join(tmpdir(), "release-evidence-"));
	const runCache = new Map<string, RunView | Error>();
	try {
		const fetchAsset = (name: string): Uint8Array | undefined => {
			if (options.assetsDir) {
				const path = join(options.assetsDir, name);
				return existsSync(path)
					? new Uint8Array(readFileSync(path))
					: undefined;
			}
			return downloadAsset(repo, tag as string, name, workDir, options.root);
		};
		// Every evidence and fragment asset on the release is downloaded and
		// hashed; the remote digest is a cross-check, never a substitute.
		const hashed = new Map<string, Uint8Array>();
		for (const asset of release?.assets ?? []) {
			if (
				!ASSET_NAME.test(asset.name) &&
				!FRAGMENT_ASSET_NAME.test(asset.name)
			) {
				// Anything published under an evidence-like name must be one of
				// the two recorded forms; a near miss is not someone else's file.
				if (/^(?:release-)?evidence-/i.test(asset.name))
					failures.push(
						`release asset ${asset.name} has an evidence name but is neither a recorded evidence asset nor a manifest fragment`,
					);
				continue;
			}
			const data = fetchAsset(asset.name);
			if (!data) {
				failures.push(`could not download ${asset.name}`);
				continue;
			}
			const sha256 = sha256Hex(data);
			if (asset.digest && asset.digest !== `sha256:${sha256}`)
				failures.push(
					`asset ${asset.name} digest differs from its downloaded content`,
				);
			if (asset.size !== data.length)
				failures.push(
					`asset ${asset.name} size differs from its downloaded content`,
				);
			hashed.set(asset.name, data);
			releaseAssets.push({ name: asset.name, size: data.length, sha256 });
		}
		releaseAssets.sort((a, b) =>
			a.name < b.name ? -1 : a.name > b.name ? 1 : 0,
		);

		for (const entry of manifest.entries) {
			const data = hashed.get(entry.asset);
			if (!data) {
				failures.push(
					`asset ${entry.asset} (${entry.id}) is not attached to ${tag}`,
				);
				continue;
			}
			if (data.length !== entry.size) {
				failures.push(
					`asset ${entry.asset} is ${data.length} bytes, manifest says ${entry.size}`,
				);
				continue;
			}
			if (sha256Hex(data) !== entry.sha256) {
				failures.push(
					`asset ${entry.asset} sha256 does not match the manifest`,
				);
				continue;
			}
			if (registry)
				failures.push(
					...entryAssetProblems(entry, data, registry, options.root, tag),
				);
			failures.push(
				...producerFailures(entry, repo, options.root, runCache, registry),
			);
			verified += 1;
		}
		// Every evidence-named asset is published with the candidate and locked
		// at promotion, so none may go unchecked: an evidence asset must be a
		// manifest entry (checked above), and a fragment is checked here.
		const recorded = new Set(manifest.entries.map((entry) => entry.asset));
		for (const asset of releaseAssets)
			if (ASSET_NAME.test(asset.name) && !recorded.has(asset.name))
				failures.push(
					`release asset ${asset.name} is not recorded in the manifest; delete it from ${tag} or record it with import`,
				);
		for (const [name, data] of hashed)
			if (FRAGMENT_ASSET_NAME.test(name))
				for (const problem of fragmentAssetProblems(
					data,
					manifest,
					repo,
					tag as string,
				))
					failures.push(`fragment ${name}: ${problem}`);
	} finally {
		if (!options.assetsDir) rmSync(workDir, { recursive: true, force: true });
	}

	let status: ReleaseStatus | undefined;
	try {
		status = loadStatus(options.root);
		if (registry)
			failures.push(
				...checkClaimBindings(
					status,
					manifest,
					registry,
					!options.integrityOnly,
				),
			);
	} catch (error) {
		failures.push(
			`release-status: ${error instanceof Error ? error.message : String(error)}`,
		);
	}

	// Promotion lock: once promoted, the release must stay exactly as verified.
	const promotion = manifest.promotion;
	if (options.requireReady) {
		if (status?.candidate.readiness !== "ready")
			failures.push("release-status readiness is not ready");
		if (!promotion) failures.push("manifest has no promotion lock");
	}
	if (promotion) {
		if (tagCommit !== undefined && promotion.tagCommit !== tagCommit)
			failures.push(
				`tag ${tag} moved since promotion (${promotion.tagCommit} -> ${tagCommit})`,
			);
		if (JSON.stringify(promotion.assets) !== JSON.stringify(releaseAssets))
			failures.push(`evidence assets on ${tag} changed since promotion`);
		if (status && status.candidate.readiness !== "ready")
			failures.push(
				"manifest is promoted but release-status readiness is not ready",
			);
	} else if (status?.candidate.readiness === "ready")
		failures.push(
			"release-status is ready but the manifest has no promotion lock",
		);
	return report();
}
