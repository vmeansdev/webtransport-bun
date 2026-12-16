import { createHash } from "node:crypto";
import { mkdirSync, readFileSync, realpathSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import sources from "./sources.json";

export const archiveCommit = "0f8caa0d2a5fe54e27c753786746c722e6c201af";
const manifestHash =
	"05816487da4da6b7f27a69b2667c109585c989966c04a22b808dd451723e4bf8";

function sha(raw: Uint8Array) {
	return createHash("sha256").update(raw).digest("hex");
}

export function verifyBlob(raw: Uint8Array, expected: string, label: string) {
	if (sha(raw) !== expected) throw new Error(`Digest mismatch for ${label}`);
}

function git(repository: string, ...args: string[]) {
	const proc = Bun.spawnSync(
		["git", "--no-replace-objects", "-C", repository, ...args],
		{ timeout: 30000 },
	);
	if (proc.exitCode !== 0)
		throw new Error(`Missing archived Git object ${args.at(-1)}`);
	return proc.stdout;
}

// Verify the complete offload against a separate product history. Never execute
// anything in the archived checkout, even when every digest matches.
export function checkOffload(directory: string, repository: string) {
	const root = realpathSync(directory);
	const manifest = readFileSync(join(root, "SHA256SUMS"));
	verifyBlob(manifest, manifestHash, "October 29 manifest");
	const files = new Map<string, string>();
	for (const line of git(repository, "ls-tree", "-r", archiveCommit)
		.toString()
		.trimEnd()
		.split("\n")) {
		const [meta, path] = line.split("\t");
		const id = meta?.split(" ")[2];
		if (!path || !id) throw Error("Invalid Git tree");
		files.set(path, id);
	}
	const seen = new Set<string>();
	for (const line of manifest.toString().trimEnd().split("\n")) {
		const name = line.slice(66);
		const path = join(root, name);
		if (seen.has(name) || !files.has(name) || realpathSync(path) !== path)
			throw Error(`Unexpected archive entry ${name}`);
		const raw = readFileSync(path);
		verifyBlob(raw, line.slice(0, 64), name);
		const blob = createHash("sha1")
			.update(`blob ${raw.length}\0`)
			.update(raw)
			.digest("hex");
		if (blob !== files.get(name)) throw Error(`Git tree mismatch for ${name}`);
		seen.add(name);
	}
	if (seen.size !== 1916) throw Error("Incomplete offload");
	return seen.size;
}

export function recover(probes: string, destination: string) {
	const rows = [];
	for (const [gate, source] of Object.entries(sources)) {
		for (const kind of ["registration", "conductor"] as const) {
			const { path, sha256 } = source[kind];
			const raw = git(probes, "cat-file", "blob", `${source.snapshot}:${path}`);
			verifyBlob(raw, sha256, path);
			rows.push({ gate, kind, raw });
		}
	}
	// Write inert review copies only after the entire inventory verifies.
	mkdirSync(destination);
	for (const { gate, kind, raw } of rows) {
		writeFileSync(join(destination, `${gate}-${kind}.txt`), raw, {
			flag: "wx",
			mode: 0o600,
		});
	}
	return rows.length;
}

if (import.meta.main) {
	const [archive, probes, dest] = Bun.argv.slice(2);
	if (!archive || !probes || !dest)
		throw Error(
			"Expected offload, probe Git repository and new output directory",
		);
	console.log("Verified offload files", checkOffload(archive, process.cwd()));
	console.log("Recovered source references", recover(probes, dest));
	console.log("Source inventory only. No campaign results certified.");
}
