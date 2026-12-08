import { spawnSync } from "node:child_process";
import { SHA40 } from "./constants.ts";
import { isObject } from "./manifest-shape.ts";

// ---------------------------------------------------------------------------
// External commands (gh, git). Tests swap gh for a fake through
// RELEASE_EVIDENCE_GH, a JSON array giving the argv prefix to run.

export type CommandResult = { status: number; stdout: string; stderr: string };

export function ghCommand(): string[] {
	const override = process.env.RELEASE_EVIDENCE_GH;
	if (!override) return ["gh"];
	const parsed = JSON.parse(override) as unknown;
	if (
		!Array.isArray(parsed) ||
		parsed.length === 0 ||
		!parsed.every((p) => typeof p === "string")
	)
		throw new Error("RELEASE_EVIDENCE_GH must be a JSON array of strings");
	return parsed as string[];
}

export function runGh(args: string[], cwd: string): CommandResult {
	const [command, ...prefix] = ghCommand();
	const result = spawnSync(command as string, [...prefix, ...args], {
		cwd,
		encoding: "utf8",
		maxBuffer: 64 * 1024 * 1024,
	});
	if (result.error)
		throw new Error(`gh could not be started: ${result.error.message}`);
	return {
		status: result.status ?? 1,
		stdout: result.stdout ?? "",
		stderr: result.stderr ?? "",
	};
}

export function runGit(args: string[], cwd: string): CommandResult {
	const result = spawnSync("git", args, {
		cwd,
		encoding: "utf8",
		maxBuffer: 16 * 1024 * 1024,
	});
	return {
		status: result.status ?? 1,
		stdout: result.stdout ?? "",
		stderr: result.stderr ?? "",
	};
}

export function ghJson(args: string[], cwd: string): unknown {
	const result = runGh(args, cwd);
	if (result.status !== 0)
		throw new Error(
			`gh ${args.slice(0, 2).join(" ")} failed: ${result.stderr.trim().split("\n")[0] ?? ""}`,
		);
	return JSON.parse(result.stdout);
}

export type ReleaseAsset = {
	name: string;
	size: number;
	digest?: string | null;
};
export type ReleaseView = {
	tagName: string;
	isPrerelease: boolean;
	isDraft?: boolean;
	isImmutable?: boolean;
	assets: ReleaseAsset[];
};

/** `undefined` when the release does not exist. */
export function viewRelease(
	repo: string,
	tag: string,
	cwd: string,
): ReleaseView | undefined {
	const result = runGh(
		[
			"release",
			"view",
			tag,
			"--repo",
			repo,
			"--json",
			"tagName,isPrerelease,isDraft,isImmutable,assets",
		],
		cwd,
	);
	if (result.status !== 0) {
		if (/not found|could not find|HTTP 404/i.test(result.stderr))
			return undefined;
		throw new Error(
			`gh release view failed: ${result.stderr.trim().split("\n")[0] ?? ""}`,
		);
	}
	return JSON.parse(result.stdout) as ReleaseView;
}

/** The commit a tag points to on the remote (annotated tags dereferenced). */
export function remoteTagCommit(
	repo: string,
	tag: string,
	cwd: string,
): string {
	const value = ghJson(
		["api", `repos/${repo}/commits/${encodeURIComponent(tag)}`],
		cwd,
	);
	const sha = isObject(value) ? value.sha : undefined;
	if (typeof sha !== "string" || !SHA40.test(sha))
		throw new Error(`could not resolve tag ${tag}`);
	return sha;
}

export function packageVersionAt(root: string, commit: string): string {
	const result = runGit(
		["show", `${commit}:packages/webtransport/package.json`],
		root,
	);
	if (result.status !== 0)
		throw new Error(
			`candidate commit ${commit} is not available locally (git fetch it first)`,
		);
	const version = (JSON.parse(result.stdout) as { version?: unknown }).version;
	if (typeof version !== "string")
		throw new Error("candidate package.json has no version");
	return version;
}
