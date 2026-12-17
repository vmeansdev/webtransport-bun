import { spawnSync } from "node:child_process";
import { resolve } from "node:path";

// The supply-chain producer runs from an empty consumer directory.
export function headCommit(
	root = resolve(import.meta.dir, ".."),
	declared = process.env.GITHUB_SHA,
): string {
	const { stdout, status } = spawnSync("git", ["rev-parse", "HEAD"], {
		cwd: root,
		encoding: "utf8",
	});
	const sha = stdout?.trim() ?? "";
	if (status !== 0 || !/^[0-9a-f]{40}$/.test(sha))
		throw new Error("record-command: cannot determine the commit");
	if (declared !== undefined && declared !== sha)
		throw new Error("record-command: GITHUB_SHA disagrees with checkout");
	return sha;
}
