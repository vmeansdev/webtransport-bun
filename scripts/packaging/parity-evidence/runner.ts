import { spawnSync } from "node:child_process";
import { readFileSync, writeFileSync } from "node:fs";
import { join, resolve } from "node:path";
import type { Backend, BackendRun } from "./types.ts";

export const REPORT_DIR = ".release-evidence/parity";

// ---------------------------------------------------------------------------
// CLI

export function headCommit(): string {
	const fromEnv = process.env.GITHUB_SHA;
	if (fromEnv && /^[0-9a-f]{40}$/.test(fromEnv)) return fromEnv;
	const sha =
		spawnSync("git", ["rev-parse", "HEAD"], {
			encoding: "utf8",
		}).stdout?.trim() ?? "";
	if (!/^[0-9a-f]{40}$/.test(sha))
		throw new Error("parity-evidence: cannot determine the commit");
	return sha;
}

export function currentRef(): string {
	const fromEnv = process.env.GITHUB_REF_NAME;
	if (fromEnv) return fromEnv;
	const ref =
		spawnSync("git", ["rev-parse", "--abbrev-ref", "HEAD"], {
			encoding: "utf8",
		}).stdout?.trim() ?? "";
	return ref || "HEAD";
}

/**
 * Run the parity suites against one backend exactly as the release job does.
 * `reportDir` and `cwd` let the full test suite run it without touching the
 * release evidence directory; `timeoutMs` kills a run that outlives it.
 */
export async function runBackend(
	backend: Backend,
	files: readonly string[],
	{
		reportDir = REPORT_DIR,
		cwd,
		timeoutMs,
	}: { reportDir?: string; cwd?: string; timeoutMs?: number } = {},
): Promise<BackendRun> {
	const reportPath = join(reportDir, `parity-${backend}.junit.xml`);
	const command = [
		"bun",
		"test",
		"--max-concurrency=1",
		"--reporter=junit",
		`--reporter-outfile=${reportPath}`,
		...files,
	];
	const env: Record<string, string> = {
		WEBTRANSPORT_PARITY_BACKEND: backend,
		WEBTRANSPORT_SUPPRESS_INSECURE_SKIP_VERIFY_WARN: "1",
	};
	// Without this the wasm suites soft-skip when the pkg is missing.
	if (backend === "wasm") env.WEBTRANSPORT_REQUIRE_WASM = "1";
	writeFileSync(resolve(cwd ?? ".", reportPath), "");
	console.error(`parity-evidence: ${backend}: ${command.join(" ")}`);
	const startedAt = new Date().toISOString();
	// Inherited stdio: the suites are timing-sensitive and their output belongs
	// in the job log, not in this process's pipes.
	const proc = Bun.spawn(command, {
		cwd,
		timeout: timeoutMs,
		stdin: "ignore",
		stdout: "inherit",
		stderr: "inherit",
		env: { ...process.env, ...env },
	});
	const exitCode = await proc.exited;
	const finishedAt = new Date().toISOString();
	return {
		backend,
		command,
		env,
		exitCode,
		startedAt,
		finishedAt,
		report: readFileSync(resolve(cwd ?? ".", reportPath), "utf8"),
	};
}
