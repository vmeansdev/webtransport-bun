import { existsSync, readFileSync, renameSync, writeFileSync } from "node:fs";
import { MANIFEST_RELATIVE_PATH } from "./constants.ts";
import type { Manifest, ManifestEntry } from "./types.ts";
import { validateManifest } from "./validate-manifest.ts";

export function emptyManifest(repository: string): Manifest {
	return {
		schemaVersion: 1,
		repository,
		packageVersion: null,
		candidate: { commit: null, tag: null },
		claimRegistrySha256: null,
		promotion: null,
		entries: [],
	};
}

export function readJsonFile(path: string): unknown {
	return JSON.parse(readFileSync(path, "utf8"));
}

export function loadManifest(path: string): Manifest {
	if (!existsSync(path))
		throw new Error(`evidence manifest is missing: ${MANIFEST_RELATIVE_PATH}`);
	const value = readJsonFile(path);
	const errors = validateManifest(value);
	if (errors.length > 0)
		throw new Error(`invalid evidence manifest:\n - ${errors.join("\n - ")}`);
	return value as Manifest;
}

export function serializeManifest(manifest: Manifest): string {
	const sorted: Manifest = {
		...manifest,
		entries: [...manifest.entries].sort((a, b) => a.id.localeCompare(b.id)),
	};
	return `${JSON.stringify(sorted, null, "\t")}\n`;
}

/** Write via a sibling temporary file and rename, so a crash never leaves a
 * truncated record behind. */
export function writeFileAtomic(path: string, text: string): void {
	const temporary = `${path}.${process.pid}.${Date.now()}.tmp`;
	writeFileSync(temporary, text);
	renameSync(temporary, path);
}

export function writeManifest(path: string, manifest: Manifest): void {
	const errors = validateManifest(manifest);
	if (errors.length > 0)
		throw new Error(
			`refusing to write an invalid manifest:\n - ${errors.join("\n - ")}`,
		);
	writeFileAtomic(path, serializeManifest(manifest));
}

/** Add entries; an identical re-add is a no-op, a conflicting one is refused. */
export function mergeEntries(
	manifest: Manifest,
	entries: ManifestEntry[],
): number {
	let added = 0;
	for (const entry of entries) {
		if (manifest.candidate.commit !== entry.commit)
			throw new Error(
				`entry ${entry.id} is bound to ${entry.commit}, not the manifest candidate ${manifest.candidate.commit ?? "<unbound>"}`,
			);
		const existing = manifest.entries.find((e) => e.id === entry.id);
		if (existing) {
			if (JSON.stringify(existing) === JSON.stringify(entry)) continue;
			throw new Error(
				`manifest already has a different entry ${entry.id}; evidence entries are immutable`,
			);
		}
		if (manifest.entries.some((e) => e.asset === entry.asset))
			throw new Error(`manifest already records asset ${entry.asset}`);
		manifest.entries.push(entry);
		added += 1;
	}
	return added;
}
