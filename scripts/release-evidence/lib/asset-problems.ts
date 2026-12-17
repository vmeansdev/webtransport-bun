import type { ClaimRegistry } from "../../release-claims.ts";
import { type BundleMember, sha256Hex } from "./bundle.ts";
import { assetMembers, inspectMembers } from "./inspect.ts";
import { scrubFile } from "./scrub.ts";
import type { Fragment, Manifest, ManifestEntry } from "./types.ts";
import { validateFragment } from "./validate-manifest.ts";

/**
 * A manifest fragment published on the candidate pre-release: it must parse,
 * pass the fragment schema, be bound to this repository, candidate commit and
 * tag, pass the same privacy scan as evidence, and carry only entries the
 * manifest recorded unchanged.
 */
export function fragmentAssetProblems(
	data: Uint8Array,
	manifest: Pick<Manifest, "entries"> & {
		candidate: { commit: string | null };
	},
	repository: string,
	tag: string,
): string[] {
	const privacy = scrubFile("fragment.json", data, {
		repoRoots: [],
		redactHostPaths: false,
		forbiddenLiterals: [],
	});
	if (!privacy.ok) return privacy.problems.map((p) => `privacy scan: ${p}`);
	let fragment: unknown;
	try {
		fragment = JSON.parse(new TextDecoder().decode(data));
	} catch {
		return ["is not valid JSON"];
	}
	const errors = validateFragment(fragment);
	if (errors.length > 0) return errors;
	const typed = fragment as Fragment;
	const problems: string[] = [];
	if (typed.repository !== repository)
		problems.push(`is for ${typed.repository}, not ${repository}`);
	if (typed.commit !== manifest.candidate.commit)
		problems.push(
			`is bound to ${typed.commit}, not the candidate ${manifest.candidate.commit ?? "<unbound>"}`,
		);
	if (typed.tag !== null && typed.tag !== tag)
		problems.push(`is bound to tag ${typed.tag}, not ${tag}`);
	const entries = new Map(manifest.entries.map((entry) => [entry.id, entry]));
	for (const entry of typed.entries) {
		const recorded = entries.get(entry.id);
		if (!recorded)
			problems.push(`entry ${entry.id} is not recorded in the manifest`);
		else if (JSON.stringify(recorded) !== JSON.stringify(entry))
			problems.push(`entry ${entry.id} differs from the manifest record`);
	}
	return problems;
}

/**
 * Everything checked about one evidence asset's bytes, the same before
 * publication (`upload`) and after (`verify`): it is the size and sha256 its
 * entry records, it parses as the recorded single file or canonical bundle,
 * its member list matches the entry, and every member passes the privacy
 * re-scan, the claim's content allowlist and its proof validator.
 */
export function entryAssetProblems(
	entry: ManifestEntry,
	data: Uint8Array,
	registry: ClaimRegistry,
	root: string,
	tag?: string | null,
): string[] {
	if (data.length !== entry.size)
		return [
			`asset ${entry.asset} is ${data.length} bytes, its entry says ${entry.size}`,
		];
	if (sha256Hex(data) !== entry.sha256)
		return [`asset ${entry.asset} sha256 does not match its entry`];
	let members: BundleMember[];
	try {
		members = assetMembers(entry, data);
	} catch (error) {
		return [
			`asset ${entry.asset}: ${error instanceof Error ? error.message : String(error)}`,
		];
	}
	const problems: string[] = [];
	const listed = new Map(entry.files.map((file) => [file.name, file]));
	if (members.length !== entry.files.length)
		problems.push(
			`asset ${entry.asset} has ${members.length} files, its entry lists ${entry.files.length}`,
		);
	for (const member of members) {
		const file = listed.get(member.name);
		if (
			!file ||
			file.size !== member.data.length ||
			file.sha256 !== sha256Hex(member.data)
		)
			problems.push(
				`asset ${entry.asset} member ${member.name} does not match the entry's file list`,
			);
	}
	for (const problem of inspectMembers(
		members,
		{
			commit: entry.commit,
			tag,
			status: entry.status,
			claimIds: entry.claimIds,
			producerKind: entry.producer.kind,
		},
		registry,
		root,
	))
		problems.push(`asset ${entry.asset}: ${problem}`);
	return problems;
}
