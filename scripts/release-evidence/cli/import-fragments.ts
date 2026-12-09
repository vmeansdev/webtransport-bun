import { mkdtempSync, readdirSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { basename, join, resolve } from "node:path";
import {
	FRAGMENT_ASSET_NAME,
	type Fragment,
	loadManifest,
	mergeEntries,
	readJsonFile,
	runGh,
	validateFragment,
	writeManifest,
} from "../../release-evidence-lib.ts";
import {
	type Args,
	log,
	manifestPath,
	many,
	rootOf,
	UsageError,
} from "./args.ts";

// --------------------------------------------------------------------------- import

export function importCommand(args: Args): void {
	const root = rootOf(args);
	const path = manifestPath(root);
	const manifest = loadManifest(path);
	const { commit, tag } = manifest.candidate;
	if (!commit || !tag)
		throw new Error(
			"manifest has no bound candidate; run `release-evidence.ts bind` first",
		);
	let files = many(args, "--fragment").map((file) => resolve(file));
	let work: string | undefined;
	if (args.flags.has("--from-release")) {
		work = mkdtempSync(join(tmpdir(), "release-evidence-fragments-"));
		const download = runGh(
			[
				"release",
				"download",
				tag,
				"--repo",
				manifest.repository,
				"--dir",
				work,
				"--pattern",
				"release-evidence-fragment-*.json",
			],
			root,
		);
		if (download.status !== 0)
			throw new Error(`could not download fragments from ${tag}`);
		files = [
			...files,
			...readdirSync(work)
				.filter((name) => FRAGMENT_ASSET_NAME.test(name))
				.map((name) => join(work as string, name)),
		];
	}
	if (files.length === 0)
		throw new UsageError("give --fragment <file> or --from-release");
	try {
		let added = 0;
		for (const file of files) {
			const fragment = readJsonFile(file);
			const errors = validateFragment(fragment);
			if (errors.length > 0)
				throw new Error(
					`${basename(file)} is invalid:\n - ${errors.join("\n - ")}`,
				);
			const typed = fragment as Fragment;
			if (typed.repository !== manifest.repository)
				throw new Error(
					`${basename(file)} is for ${typed.repository}, not ${manifest.repository}`,
				);
			if (typed.commit !== commit)
				throw new Error(
					`${basename(file)} is bound to ${typed.commit}, not ${commit}`,
				);
			if (typed.tag !== null && typed.tag !== tag)
				throw new Error(`${basename(file)} targets ${typed.tag}, not ${tag}`);
			added += mergeEntries(manifest, typed.entries);
		}
		writeManifest(path, manifest);
		log(
			`imported ${added} new entr${added === 1 ? "y" : "ies"} from ${files.length} fragment(s)`,
		);
	} finally {
		if (work) rmSync(work, { recursive: true, force: true });
	}
}
