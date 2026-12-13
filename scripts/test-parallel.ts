#!/usr/bin/env bun
/**
 * Run `bun test` over a directory with a pool of workers, one test file per
 * process.
 *
 * `bun test packages/` runs every file in one process, one after another.
 * The suite is mostly waiting on I/O, so a pool cuts the wall time to about
 * the sum of the file times divided by the workers, and never below the
 * slowest file. The default is two workers per core: the tests wait far more
 * than they compute. A diagnostic rerun helps identify contention.
 * Any first failure fails the gate, including when the rerun succeeds.
 * Print that first output before starting the isolated attempts.
 *
 * With --coverage-dir each process writes its own LCOV report and the
 * reports from successful attempts are merged into <dir>/lcov.info. Line hits are summed per line,
 * which is exact. Bun's LCOV carries only function counts (FNF/FNH), not
 * which functions ran, so the merged FNH of a file is the highest any one
 * process reached: a lower bound of the real union, never above it.
 *
 * So for a coverage run, name with --together the directories whose tests
 * carry the function coverage that is floored: their files run in one
 * process (first job within the pool) and its counts are whole.
 *
 * Usage: bun scripts/test-parallel.ts [dir=packages] [--workers N] [--timeout-ms N]
 *        [--coverage-dir DIR] [--together DIR]... [--ignore GLOB]...
 *        [-- bun test arguments]
 */
import { mkdirSync, realpathSync, rmSync, writeFileSync } from "node:fs";
import { availableParallelism } from "node:os";
import { join, resolve } from "node:path";
import { Glob } from "bun";
import { runAttempt } from "./test-attempt.js";
import { mergeLcov } from "./lcov-merge.js";

const argv = process.argv.slice(2);
const split = argv.indexOf("--");
const args = split >= 0 ? argv.slice(0, split) : argv;
const passthrough = split >= 0 ? argv.slice(split + 1) : [];
const flag = (name: string): string | undefined => {
	const at = args.indexOf(name);
	return at >= 0 ? args[at + 1] : undefined;
};
const values = (name: string) => args.filter((_, i) => args[i - 1] === name);
const together = values("--together");
const ignored = values("--ignore").map((pattern) => new Glob(pattern));
const flagValues = new Set([
	...["--workers", "--coverage-dir", "--timeout-ms"]
		.map(flag)
		.filter((v) => v !== undefined),
	...together,
	...values("--ignore"),
]);
const workers = Number(
	flag("--workers") ?? Math.max(2, availableParallelism() * 2),
);
const timeoutMs = args.includes("--timeout-ms")
	? Number(flag("--timeout-ms"))
	: 180_000;
if (!Number.isInteger(timeoutMs) || timeoutMs < 1 || timeoutMs > 180_000) {
	console.error(
		"test-parallel: --timeout-ms must be an integer from 1 to 180000",
	);
	process.exit(2);
}
const pool = new AbortController();
const coverageDir = flag("--coverage-dir");
const dir =
	args.find((a) => !a.startsWith("--") && !flagValues.has(a)) ?? "packages";
if (!Number.isInteger(workers) || workers < 1) {
	console.error("test-parallel: --workers needs a positive integer");
	process.exit(2);
}

// Forward slashes on every platform, so the filters below and the "./" form
// bun test takes as an exact path work on Windows too.
const files = [...new Glob("**/*.test.ts").scanSync({ cwd: dir })]
	.map((f) => join(dir, f).replaceAll("\\", "/"))
	.filter((f) => !f.includes("node_modules/"))
	.filter((f) => !ignored.some((glob) => Glob.prototype.match.call(glob, f)))
	.sort();
if (files.length === 0) {
	console.error(`test-parallel: no test files under ${dir}`);
	process.exit(2);
}

type Run = { code: number; output: string; seconds: number; tests: number };

if (coverageDir) {
	rmSync(join(coverageDir, "lcov.info"), { force: true });
	rmSync(join(coverageDir, "parts"), { recursive: true, force: true });
	mkdirSync(join(coverageDir, "parts"), { recursive: true });
}
let part = 0;

async function run(paths: string[]): Promise<Run> {
	const started = performance.now();
	const attemptDir = coverageDir
		? join(coverageDir, "parts", String(part++))
		: undefined;
	const coverage = attemptDir
		? ["--coverage", "--coverage-reporter=lcov", `--coverage-dir=${attemptDir}`]
		: [];
	const exact = paths.map((p) => (p.startsWith("/") ? p : `./${p}`));
	const { code, output } = await runAttempt(
		[process.execPath, "test", ...coverage, ...passthrough, ...exact],
		paths.join(", "),
		timeoutMs,
		pool,
	);
	if (attemptDir && code !== 0) {
		rmSync(attemptDir, { recursive: true, force: true });
	}

	const summary = [...output.matchAll(/^Ran (\d+) tests?\b/gm)].at(-1);
	return {
		code,
		output,
		tests: Number(summary?.[1] ?? 0),
		seconds: (performance.now() - started) / 1000,
	};
}

const inGroup = (file: string) =>
	together.some((d) => file.startsWith(d.endsWith("/") ? d : `${d}/`));
const group = files.filter(inGroup);
// Keep the smoke test's wall-clock process cleanup checks away from
// competing child processes. Explicit coverage groups stay intact.
const standalone = files.filter((file) => !inGroup(file));
const smoke =
	"packages/webtransport/test/repo-gates/internal-package-artifact.test.ts";
const beforePool = standalone.includes(smoke) ? [smoke] : undefined;
const queue: string[][] = [
	...(group.length > 0 ? [group] : []),
	...standalone.filter((f) => f !== smoke).map((f) => [f]),
];
const started = performance.now();
const failed: string[][] = [];
const slowest: { file: string; seconds: number }[] = [];
let tests = 0;
async function runAndRecord(job: string[]) {
	const result = await run(job);
	const file = job.length === 1 ? (job[0] ?? "") : together.join(" + ");
	slowest.push({ file, seconds: result.seconds });
	if (result.code === 0) tests += result.tests;
	else {
		console.log(
			`FAILED ${job === beforePool ? "before" : "in"} pool: ${file}\n${result.output}`,
		);
		failed.push(job);
	}
}
if (beforePool) await runAndRecord(beforePool);
await Promise.all(
	Array.from({ length: Math.min(workers, queue.length) }, async () => {
		for (
			let job = queue.shift();
			job && !pool.signal.aborted;
			job = queue.shift()
		) {
			await runAndRecord(job);
		}
	}),
);
const poolSeconds = (performance.now() - started) / 1000;

const exitCode = failed.length ? 1 : 0;
for (const job of failed) {
	if (pool.signal.aborted) break;
	const name = job.length === 1 ? job[0] : together.join(" + ");
	const again = await run(job);
	tests += again.tests;
	if (again.code === 0) {
		console.log(
			job === beforePool
				? `passed on retry, failed before the pool: ${name}`
				: `passed alone, failed in the pool: ${name}`,
		);
		continue;
	}
	console.log(`FAILED again: ${name}\n${again.output}`);
}
if (coverageDir) {
	const reports = [
		...new Glob("parts/*/lcov.info").scanSync({ cwd: coverageDir }),
	].map((f) => join(coverageDir, f));
	writeFileSync(
		join(coverageDir, "lcov.info"),
		mergeLcov(
			await Promise.all(reports.map((f) => Bun.file(f).text())),
			// Windows can preserve a junction or DOS short name in the child's cwd.
			realpathSync.native(resolve(import.meta.dir, "..")),
			realpathSync.native(process.cwd()),
		),
	);
	rmSync(join(coverageDir, "parts"), { recursive: true, force: true });
	console.log(`coverage: merged ${reports.length} reports`);
}
slowest.sort((a, b) => b.seconds - a.seconds);
for (const { file, seconds } of slowest.slice(0, 5))
	console.log(`slow: ${seconds.toFixed(0)}s ${file}`);
console.log(
	`test-parallel: ${tests} tests in ${files.length} files, ${workers} workers, ${poolSeconds.toFixed(0)}s, ${exitCode === 0 ? "passed" : "failed"}`,
);
process.exit(exitCode);
