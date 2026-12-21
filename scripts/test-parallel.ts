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
import {
	mkdirSync,
	mkdtempSync,
	realpathSync,
	rmSync,
	writeFileSync,
} from "node:fs";
import { availableParallelism, tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { Glob } from "bun";
import { mergeLcov } from "./lcov-merge.js";
import { parseJunit } from "./packaging/parity-evidence/junit.ts";
import { runAttempt } from "./test-attempt.js";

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
	args.find((a, i) => !a.startsWith("--") && !args[i - 1]?.startsWith("--")) ??
	"packages";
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

// Bun 1.5.0 emits one JUnit suite per nonempty file. A
// nested test command can print its own summary, even before an early exit.
const reportsRoot = mkdtempSync(join(tmpdir(), "bun-pool-"));
process.once("exit", () =>
	rmSync(reportsRoot, { recursive: true, force: true }),
);
// Windows Bun may report a junction target relative to a short-name cwd.
// Compare actual files so a valid alias works without accepting a basename.
function fileIdentity(path: string) {
	try {
		const canonical = realpathSync.native(resolve(path));
		return process.platform === "win32" ? canonical.toLowerCase() : canonical;
	} catch {
		return undefined;
	}
}
function counts(xml: string, paths: string[]) {
	const pending = new Set(paths.map(fileIdentity));
	if (pending.has(undefined) || pending.size !== paths.length) return;
	let tests = 0,
		skipped = 0,
		failed = 0;
	let todo = 0;
	try {
		for (const suite of parseJunit(xml, true)) {
			if (
				!pending.delete(fileIdentity(suite.file.replaceAll("\\", "/"))) ||
				suite.tests === 0
			)
				return;
			tests += suite.tests;
			skipped += suite.skipped;
			failed += suite.failed;
			todo += suite.cases.filter((c) => c.status === "todo").length;
		}
	} catch {
		return;
	}
	if (pending.size || todo > skipped) return;
	return {
		tests: tests - skipped - failed,
		skipped: skipped - todo,
		todo,
		failed,
	};
}

if (coverageDir) {
	rmSync(join(coverageDir, "lcov.info"), { force: true });
	rmSync(join(coverageDir, "parts"), { recursive: true, force: true });
	mkdirSync(join(coverageDir, "parts"), { recursive: true });
}
let part = 0;

async function run(paths: string[]) {
	const report = join(reportsRoot, String(part++));
	const started = performance.now();
	const attemptDir = coverageDir
		? join(coverageDir, "parts", String(part))
		: undefined;
	const coverage = attemptDir
		? ["--coverage", "--coverage-reporter=lcov", `--coverage-dir=${attemptDir}`]
		: [];
	const exact = paths.map((p) => (p.startsWith("/") ? p : `./${p}`));
	let { code, output } = await runAttempt(
		[
			process.execPath,
			"test",
			"--reporter=junit",
			`--reporter-outfile=${report}`,
			...coverage,
			...passthrough,
			...exact,
		],
		paths.join(", "),
		timeoutMs,
		pool,
	);
	const summary = counts(
		await Bun.file(report)
			.text()
			.catch(() => ""),
		paths,
	);
	if (code === 0 && (!summary || summary.failed)) {
		code = 1;
		output += `\nMissing or invalid per-file Bun test results: ${paths.join(", ")}`;
	}
	if (attemptDir && code !== 0) {
		rmSync(attemptDir, { recursive: true, force: true });
	}

	return {
		code,
		output,
		summary,
		seconds: (performance.now() - started) / 1000,
	};
}

const inGroup = (file: string) =>
	together.includes(".") ||
	together.some((d) => file.startsWith(d.endsWith("/") ? d : `${d}/`));
const group = files.filter(inGroup);
// Keep the smoke test's wall-clock process cleanup checks away from
// competing child processes. Explicit coverage groups stay intact.
const standalone = files.filter((file) => !inGroup(file));
const smoke =
	"packages/webtransport/test/repo-gates/internal-package-artifact.test.ts";
// Git Bash starts several processes even for one H7 capacity decision.
// On Windows avoid starting it alongside a full pool of nested CLI suites.
// After close, the kernel can assign the released port to any concurrent
// port-zero bind before the next synchronous createServer. Preserve the
// one-shot assertion and keep competing pool listeners out of that interval.
const isolated = new Set([
	smoke,
	"packages/webtransport/test/native/server/server-close-socket-release.test.ts",
]);
if (process.platform === "win32") {
	isolated.add(
		"packages/webtransport/test/repo-gates/internal-actions-policy-workflows.test.ts",
	);
}
const beforePool = standalone.filter((f) => isolated.has(f)).map((f) => [f]);
const queue: string[][] = [
	...(group.length > 0 ? [group] : []),
	...standalone.filter((f) => !isolated.has(f)).map((f) => [f]),
];
const started = performance.now();
const failed: string[][] = [];
const slowest: { file: string; seconds: number }[] = [];
let tests = 0,
	skipped = 0,
	todo = 0,
	failures = 0;
async function runAndRecord(job: string[]) {
	const result = await run(job);
	const file = job.length === 1 ? (job[0] ?? "") : together.join(" + ");
	slowest.push({ file, seconds: result.seconds });
	if (result.summary) {
		tests += result.summary.tests;
		skipped += result.summary.skipped;
		todo += result.summary.todo;
		failures += result.summary.failed;
	}
	if (result.code !== 0) {
		console.log(
			`FAILED ${beforePool.includes(job) ? "before" : "in"} pool: ${file}\n${result.output}`,
		);
		failed.push(job);
	}
}
for (const job of beforePool) await runAndRecord(job);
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

if (!failed.length && !tests) console.error("test-parallel: no tests executed");
const exitCode = failed.length || !tests ? 1 : 0;
for (const job of failed) {
	if (pool.signal.aborted) break;
	const name = job.length === 1 ? job[0] : together.join(" + ");
	const again = await run(job);

	if (again.code === 0) {
		console.log(
			beforePool.includes(job)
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
	`test-parallel: ${tests} passed, ${skipped} skipped, ${todo} todo, ${failures} failed cases, ${failed.length} failed jobs in ${files.length} files, ${workers} workers, ${poolSeconds.toFixed(0)}s, ${exitCode === 0 ? "passed" : "failed"}`,
);
process.exit(exitCode);
