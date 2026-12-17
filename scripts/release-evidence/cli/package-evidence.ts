import { existsSync, mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { hostname, userInfo } from "node:os";
import { dirname, join, resolve } from "node:path";
import {
	ASSET_NAME,
	type BundleFile,
	CLAIM_ID,
	collectInputs,
	createTarGz,
	ENTRY_ID,
	type EvidenceStatus,
	inspectMembers,
	loadWorkingRegistry,
	type ManifestEntry,
	mergeEntries,
	scrubFile,
	sha256Hex,
	validateFragment,
	writeManifest,
} from "../../release-evidence-lib.ts";
import {
	type Args,
	defaultAssetsDir,
	log,
	many,
	one,
	rootOf,
	UsageError,
} from "./args.ts";
import {
	loadTarget,
	type PackageInput,
	type PackageTarget,
	slug,
	targetCommit,
	targetRepository,
	utcStamp,
} from "./package-target.ts";

export function packageEvidence(
	args: Args,
	root: string,
	target: PackageTarget,
	input: PackageInput,
): ManifestEntry {
	const commit = targetCommit(target);
	const explicitCommit = one(args, "--commit");
	if (explicitCommit && explicitCommit !== commit)
		throw new Error(
			`--commit ${explicitCommit} differs from the bound candidate ${commit}`,
		);
	const claimIds = many(args, "--claim");
	if (claimIds.length === 0)
		throw new UsageError("at least one --claim is required");
	for (const claim of claimIds)
		if (!CLAIM_ID.test(claim))
			throw new UsageError(`invalid claim id ${claim}`);
	const status = (one(args, "--status") ?? "passed") as EvidenceStatus;
	if (status !== "passed" && status !== "failed")
		throw new UsageError("--status must be passed or failed");
	const createdAt = one(args, "--created-at") ?? new Date().toISOString();
	if (new Date(Date.parse(createdAt)).toISOString() !== createdAt)
		throw new UsageError("--created-at must be an ISO-8601 UTC timestamp");

	const producer = input.producer;
	const defaultId =
		producer.kind === "github-actions"
			? `${claimIds[0]}-${slug(producer.workflow)}-${producer.runId}-${producer.runAttempt}`
			: `${claimIds[0]}-local-${utcStamp(new Date(createdAt))}`;
	const id = one(args, "--id") ?? input.defaultId ?? defaultId;
	if (!ENTRY_ID.test(id))
		throw new UsageError(`entry id ${id} must match ${ENTRY_ID}`);

	const repoRoots = [...many(args, "--repo-root"), root].map((p) =>
		resolve(p).replace(/[\\/]+$/, ""),
	);
	const members = collectInputs(input.inputs);
	const problems: string[] = [];
	const scrubbed = members.map((member) => {
		const result = scrubFile(member.name, member.data, {
			repoRoots,
			redactHostPaths: args.flags.has("--redact-host-paths"),
			forbiddenLiterals: input.forbidden,
		});
		if (!result.ok) {
			problems.push(...result.problems);
			return member;
		}
		return { name: member.name, data: result.data };
	});
	if (problems.length > 0)
		throw new Error(
			`evidence refused by the privacy scan:\n - ${problems.join("\n - ")}`,
		);
	const registry = loadWorkingRegistry(
		root,
		target.kind === "manifest" ? target.manifest.claimRegistrySha256 : null,
	);
	const contentProblems = inspectMembers(
		scrubbed,
		{
			commit,
			tag:
				target.kind === "manifest"
					? target.manifest.candidate.tag
					: target.fragment.tag,
			status,
			claimIds,
			producerKind: producer.kind,
		},
		registry,
		root,
	);
	if (contentProblems.length > 0)
		throw new Error(
			`evidence content does not support status=${status}:\n - ${contentProblems.join("\n - ")}`,
		);

	const single =
		scrubbed.length === 1 &&
		scrubbed[0]?.name.endsWith(".json") &&
		!args.flags.has("--bundle");
	const asset = single ? `evidence-${id}.json` : `evidence-${id}.tar.gz`;
	if (!ASSET_NAME.test(asset))
		throw new Error(`asset name ${asset} is not publishable`);
	const data = single
		? (scrubbed[0]?.data as Uint8Array)
		: createTarGz(scrubbed);
	const files: BundleFile[] = scrubbed
		.map((member) => ({
			name: member.name,
			size: member.data.length,
			sha256: sha256Hex(member.data),
		}))
		.sort((a, b) => (a.name < b.name ? -1 : a.name > b.name ? 1 : 0));

	const outDir = resolve(one(args, "--out-dir") ?? defaultAssetsDir(root));
	mkdirSync(outDir, { recursive: true });
	const assetPath = join(outDir, asset);
	if (
		existsSync(assetPath) &&
		sha256Hex(new Uint8Array(readFileSync(assetPath))) !== sha256Hex(data)
	)
		throw new Error(
			`${asset} already exists in the output directory with different content`,
		);
	writeFileSync(assetPath, data);

	const entry: ManifestEntry = {
		id,
		claimIds,
		asset,
		size: data.length,
		sha256: sha256Hex(data),
		commit,
		status,
		producer,
		createdAt,
		files,
	};
	if (target.kind === "manifest") {
		mergeEntries(target.manifest, [entry]);
		writeManifest(target.path, target.manifest);
	} else {
		const existing = target.fragment.entries.find((e) => e.id === entry.id);
		if (existing && JSON.stringify(existing) !== JSON.stringify(entry))
			throw new Error(`fragment already has a different entry ${entry.id}`);
		if (!existing) target.fragment.entries.push(entry);
		const errors = validateFragment(target.fragment);
		if (errors.length > 0)
			throw new Error(`invalid fragment:\n - ${errors.join("\n - ")}`);
		mkdirSync(dirname(target.path), { recursive: true });
		writeFileSync(
			target.path,
			`${JSON.stringify(target.fragment, null, "\t")}\n`,
		);
	}
	log(
		`packaged ${asset} (${entry.size} bytes, sha256 ${entry.sha256}) for ${claimIds.join(", ")}`,
	);
	return entry;
}

/** The operator's login and machine name must not reach published evidence.
 * The repository owner is already public (it is in every asset URL), so it is
 * not treated as a leak when the login happens to be the same word; host paths
 * under a home directory are still refused by the path rules. */
export function localForbiddenLiterals(
	args: Args,
	repository: string,
): string[] {
	const owner = repository.split("/")[0]?.toLowerCase();
	const literals = [...many(args, "--forbid")];
	try {
		literals.push(userInfo().username);
	} catch {
		// no passwd entry; nothing to add
	}
	const host = hostname();
	literals.push(host, host.split(".")[0] ?? host);
	return literals.filter(
		(literal) => literal.length >= 3 && literal.toLowerCase() !== owner,
	);
}

/** `package` is for local producers only. CI evidence must be the bytes of a
 * named artifact of the producing run, so it comes in through `fetch`. */
export function packageCommand(args: Args): void {
	const root = rootOf(args);
	const target = loadTarget(args, root, one(args, "--repo"));
	const inputs = many(args, "--input");
	if (inputs.length === 0)
		throw new UsageError("at least one --input is required");
	if (one(args, "--run-id") !== undefined)
		throw new UsageError(
			"package --run-id is not accepted: CI evidence must be downloaded from the run's artifact with `fetch --run <id> --artifact <name>`",
		);
	const local = one(args, "--local");
	if (local === undefined)
		throw new UsageError("name the local producer with --local <description>");
	packageEvidence(args, root, target, {
		inputs,
		producer: { kind: "local", description: local },
		forbidden: localForbiddenLiterals(args, targetRepository(target)),
	});
}
