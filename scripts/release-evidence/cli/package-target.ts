import { existsSync } from "node:fs";
import { basename, resolve } from "node:path";
import {
	FRAGMENT_ASSET_NAME,
	FRAGMENT_KIND,
	type Fragment,
	loadManifest,
	type Manifest,
	type Producer,
	RELEASE_TAG,
	readJsonFile,
	SHA40,
	validateFragment,
} from "../../release-evidence-lib.ts";
import { type Args, manifestPath, one, required, UsageError } from "./args.ts";

// --------------------------------------------------------------------------- package

export type PackageTarget =
	| { kind: "manifest"; path: string; manifest: Manifest }
	| { kind: "fragment"; path: string; fragment: Fragment };

export function loadTarget(
	args: Args,
	root: string,
	repoOverride?: string,
): PackageTarget {
	const fragmentPath = one(args, "--fragment");
	if (fragmentPath) {
		const path = resolve(fragmentPath);
		if (!FRAGMENT_ASSET_NAME.test(basename(path)))
			throw new UsageError(
				`fragment file name must match ${FRAGMENT_ASSET_NAME}`,
			);
		if (existsSync(path)) {
			const fragment = readJsonFile(path);
			const errors = validateFragment(fragment);
			if (errors.length > 0)
				throw new Error(`invalid fragment:\n - ${errors.join("\n - ")}`);
			return { kind: "fragment", path, fragment: fragment as Fragment };
		}
		const commit = required(args, "--commit");
		if (!SHA40.test(commit))
			throw new UsageError("--commit must be a 40-character commit");
		const tag = one(args, "--tag") ?? null;
		if (tag !== null && !RELEASE_TAG.test(tag))
			throw new UsageError("--tag must look like v1.0.0-rc.2");
		const repository =
			repoOverride ??
			process.env.GITHUB_REPOSITORY ??
			loadManifest(manifestPath(root)).repository;
		return {
			kind: "fragment",
			path,
			fragment: {
				schemaVersion: 1,
				kind: FRAGMENT_KIND,
				repository,
				commit,
				tag,
				entries: [],
			},
		};
	}
	const path = manifestPath(root);
	return { kind: "manifest", path, manifest: loadManifest(path) };
}

export function targetCommit(target: PackageTarget): string {
	if (target.kind === "fragment") return target.fragment.commit;
	const commit = target.manifest.candidate.commit;
	if (!commit)
		throw new Error(
			"manifest has no bound candidate; run `release-evidence.ts bind` first",
		);
	return commit;
}

export function targetRepository(target: PackageTarget): string {
	return target.kind === "fragment"
		? target.fragment.repository
		: target.manifest.repository;
}

export function slug(value: string): string {
	return value
		.toLowerCase()
		.replace(/[^a-z0-9.-]+/g, "-")
		.replace(/^-+|-+$/g, "");
}

export function utcStamp(date: Date): string {
	return date
		.toISOString()
		.replace(/[-:]/g, "")
		.replace(/\.\d+Z$/, "z")
		.toLowerCase();
}

export type PackageInput = {
	inputs: string[];
	producer: Producer;
	forbidden: string[];
	defaultId?: string;
};
