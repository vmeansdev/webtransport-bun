import {
	chmodSync,
	existsSync,
	mkdtempSync,
	readFileSync,
	rmSync,
	writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import { basename, join, relative, resolve } from "node:path";
import { parseRegistry } from "../../release-claims.ts";
import {
	entryAssetProblems,
	FRAGMENT_ASSET_NAME,
	type Fragment,
	fragmentAssetProblems,
	loadManifest,
	MANIFEST_RELATIVE_PATH,
	type ManifestEntry,
	RELEASE_TAG,
	registryTextAt,
	remoteTagCommit,
	runGh,
	sha256Hex,
	validateFragment,
	viewRelease,
} from "../../release-evidence-lib.ts";
import {
	type Args,
	defaultAssetsDir,
	log,
	manifestPath,
	one,
	rootOf,
	UsageError,
} from "./args.ts";
import { reconcileUpload, remoteSha256 } from "./reconcile.ts";

// --------------------------------------------------------------------------- upload

export function uploadCommand(args: Args): void {
	const root = rootOf(args);
	const execute = args.flags.has("--execute");
	const fragmentPath = one(args, "--fragment");
	let entries: ManifestEntry[];
	let repository: string;
	let tag: string | null;
	/** The commit the evidence being uploaded is bound to. */
	let boundCommit: string | null;
	/** The fragment, read once: the bytes parsed, validated and uploaded are
	 * the same buffer. */
	const extraFiles: { name: string; data: Uint8Array }[] = [];
	if (fragmentPath) {
		const fragmentBytes = new Uint8Array(readFileSync(resolve(fragmentPath)));
		let fragment: unknown;
		try {
			fragment = JSON.parse(new TextDecoder().decode(fragmentBytes));
		} catch {
			throw new Error(`fragment ${basename(fragmentPath)} is not valid JSON`);
		}
		const errors = validateFragment(fragment);
		if (errors.length > 0)
			throw new Error(`invalid fragment:\n - ${errors.join("\n - ")}`);
		if (!FRAGMENT_ASSET_NAME.test(basename(fragmentPath)))
			throw new UsageError(
				`fragment file name must match ${FRAGMENT_ASSET_NAME}`,
			);
		const typed = fragment as Fragment;
		entries = typed.entries;
		repository = typed.repository;
		tag = typed.tag;
		boundCommit = typed.commit;
		extraFiles.push({ name: basename(fragmentPath), data: fragmentBytes });
	} else {
		const manifest = loadManifest(manifestPath(root));
		entries = manifest.entries;
		repository = manifest.repository;
		tag = manifest.candidate.tag;
		boundCommit = manifest.candidate.commit;
	}
	repository = one(args, "--repo") ?? repository;
	tag = one(args, "--tag") ?? tag;
	if (!tag || !RELEASE_TAG.test(tag))
		throw new UsageError("no candidate tag: pass --tag or bind the manifest");
	if (!tag.includes("-"))
		throw new Error(
			`evidence is attached to a candidate pre-release; ${tag} is not a pre-release tag`,
		);
	// Evidence goes only to the pre-release of the commit it is bound to: the
	// tag is resolved on GitHub, never trusted from the command line.
	const tagCommit = remoteTagCommit(repository, tag, root);
	if (boundCommit === null || tagCommit !== boundCommit)
		throw new Error(
			`tag ${tag} points to ${tagCommit}, not the evidence candidate ${boundCommit ?? "<unbound>"}`,
		);
	for (const entry of entries)
		if (entry.commit !== tagCommit)
			throw new Error(
				`${entry.asset} is bound to ${entry.commit}, but tag ${tag} points to ${tagCommit}`,
			);
	const assetsDir = resolve(
		one(args, "--assets-dir") ?? defaultAssetsDir(root),
	);

	// Every file is read exactly once. These buffers are what gets validated,
	// staged and uploaded; the original paths are never handed to gh, so a
	// file replaced after validation cannot be what is published.
	const local: {
		name: string;
		data: Uint8Array;
		sha256: string;
		size: number;
	}[] = [];
	const entryBytes = new Map<string, Uint8Array>();
	for (const entry of entries) {
		const path = join(assetsDir, entry.asset);
		if (!existsSync(path))
			throw new Error(
				`${entry.asset} is missing from ${relative(root, assetsDir) || "."}`,
			);
		const data = new Uint8Array(readFileSync(path));
		if (data.length !== entry.size || sha256Hex(data) !== entry.sha256)
			throw new Error(
				`${entry.asset} on disk does not match its manifest entry`,
			);
		entryBytes.set(entry.asset, data);
		local.push({
			name: entry.asset,
			data,
			sha256: entry.sha256,
			size: entry.size,
		});
	}
	for (const file of extraFiles)
		local.push({
			name: file.name,
			data: file.data,
			sha256: sha256Hex(file.data),
			size: file.data.length,
		});

	// Publication is the privacy boundary: the exact bytes about to be
	// attached go through the same checks verify applies afterwards, before
	// anything is created or uploaded. A hand-edited fragment or asset that
	// would only fail verify later is refused here, while it is still private.
	const registry = parseRegistry(registryTextAt(root, tagCommit));
	const refused: string[] = [];
	for (const entry of entries)
		refused.push(
			...entryAssetProblems(
				entry,
				entryBytes.get(entry.asset) as Uint8Array,
				registry,
				root,
				tag,
			),
		);
	for (const file of extraFiles)
		refused.push(
			...fragmentAssetProblems(
				file.data,
				{ candidate: { commit: tagCommit }, entries },
				repository,
				tag,
			).map((problem) => `fragment ${file.name}: ${problem}`),
		);
	if (refused.length > 0)
		throw new Error(
			`refusing to publish evidence that fails verification:\n - ${refused.join("\n - ")}`,
		);

	const release = viewRelease(repository, tag, root);
	if (!release) {
		if (!args.flags.has("--create-prerelease"))
			throw new Error(
				`release ${tag} does not exist; pass --create-prerelease to create it (the tag must already exist)`,
			);
		if (execute) {
			const created = runGh(
				[
					"release",
					"create",
					tag,
					"--repo",
					repository,
					"--prerelease",
					"--verify-tag",
					"--title",
					tag,
					"--notes",
					`Release candidate ${tag}. Evidence assets are recorded in ${MANIFEST_RELATIVE_PATH}.`,
				],
				root,
			);
			if (created.status !== 0)
				throw new Error(`could not create pre-release ${tag}`);
			log(`created pre-release ${tag}`);
		} else log(`would create pre-release ${tag}`);
	} else {
		if (!release.isPrerelease)
			throw new Error(
				`release ${tag} is not a pre-release; refusing to attach evidence`,
			);
		if (release.isImmutable)
			throw new Error(`release ${tag} is immutable and cannot take new assets`);
	}

	const pending: typeof local = [];
	for (const file of local) {
		const remote = release?.assets.find((asset) => asset.name === file.name);
		if (remote) {
			// Without a digest the attached bytes are downloaded and hashed;
			// a matching size proves nothing.
			const same = remote.digest
				? remote.digest === `sha256:${file.sha256}`
				: remoteSha256(repository, tag, file.name, root) === file.sha256;
			if (!same)
				throw new Error(
					`${file.name} is already attached to ${tag} with different content; assets are immutable`,
				);
			log(`${file.name} already attached`);
			continue;
		}
		pending.push(file);
		log(
			`${execute ? "uploading" : "would upload"} ${file.name} (${file.size} bytes)`,
		);
	}
	if (!execute) {
		log(
			`dry run: ${pending.length} asset(s) to attach to ${tag}; pass --execute to upload`,
		);
		return;
	}
	if (pending.length === 0) {
		log(`nothing to upload to ${tag}`);
		return;
	}
	// Stage the validated buffers as read-only files in a private directory
	// and upload only those. From the first upload attempt on, every exit goes
	// through reconciliation: `gh release upload` may attach some files and
	// then fail, or succeed and lose the response, so its exit status says
	// nothing certain about what is attached.
	let uploadFailure: string | undefined;
	const stage = mkdtempSync(join(tmpdir(), "release-evidence-upload-"));
	try {
		chmodSync(stage, 0o700);
		const staged = pending.map((file) => {
			const path = join(stage, file.name);
			writeFileSync(path, file.data, { mode: 0o400, flag: "wx" });
			return path;
		});
		const uploaded = runGh(
			["release", "upload", tag, "--repo", repository, ...staged],
			root,
		);
		if (uploaded.status !== 0)
			uploadFailure = `gh release upload failed: ${uploaded.stderr.trim().split("\n")[0] ?? ""}`;
	} catch (error) {
		uploadFailure = `gh release upload failed: ${error instanceof Error ? error.message : String(error)}`;
	} finally {
		rmSync(stage, { recursive: true, force: true });
	}
	reconcileUpload({
		repository,
		tag,
		tagCommit,
		root,
		wasDraft: Boolean(release?.isDraft),
		pending: pending.map(({ name, sha256 }) => ({ name, sha256 })),
		uploadFailure,
	});
}
