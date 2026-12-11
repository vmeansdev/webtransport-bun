#!/usr/bin/env bun
/**
 * Run `bun test` over a directory with a pool of workers, one test file per
 * process.
 *
 * `bun test packages/` runs every file in one process, one after another.
 * The suite is mostly waiting on I/O, so a pool cuts the wall time to about
 * the sum of the file times divided by the workers, and never below the
 * slowest file. The default is two workers per core: the tests wait far more
 * than they compute. A file that fails is run again alone, after the pool is
 * done, before it is reported, so a failure caused by a neighbour (a shared
 * fixed port, CPU starvation) is told apart from a real one.
 *
 * Usage: bun scripts/test-parallel.ts [dir=packages] [--workers N]
 */
import { availableParallelism } from "node:os";
import { join } from "node:path";
import { Glob } from "bun";

const args = process.argv.slice(2);
const workersFlag = args.indexOf("--workers");
const workers =
	workersFlag >= 0
		? Number(args[workersFlag + 1])
		: Math.max(2, availableParallelism() * 2);
const dir =
	args.find((a, i) => !a.startsWith("--") && i !== workersFlag + 1) ??
	"packages";
if (!Number.isInteger(workers) || workers < 1) {
	console.error("test-parallel: --workers needs a positive integer");
	process.exit(2);
}

const files = [...new Glob("**/*.test.ts").scanSync({ cwd: dir })]
	.filter((f) => !f.includes("node_modules/"))
	.map((f) => join(dir, f))
	.sort();
if (files.length === 0) {
	console.error(`test-parallel: no test files under ${dir}`);
	process.exit(2);
}

type Run = { code: number; output: string; seconds: number };

async function run(paths: string[]): Promise<Run> {
	const started = performance.now();
	const proc = Bun.spawn(["bun", "test", ...paths], {
		stdout: "pipe",
		stderr: "pipe",
		env: process.env,
	});
	const [out, err, code] = await Promise.all([
		new Response(proc.stdout).text(),
		new Response(proc.stderr).text(),
		proc.exited,
	]);
	return {
		code,
		output: out + err,
		seconds: (performance.now() - started) / 1000,
	};
}

const started = performance.now();
const queue = [...files];
const failed: string[] = [];
const slowest: { file: string; seconds: number }[] = [];
let tests = 0;
await Promise.all(
	Array.from({ length: Math.min(workers, files.length) }, async () => {
		for (let file = queue.shift(); file; file = queue.shift()) {
			const result = await run([file]);
			slowest.push({ file, seconds: result.seconds });
			tests += Number(result.output.match(/Ran (\d+) tests?/)?.[1] ?? 0);
			if (result.code !== 0) failed.push(file);
		}
	}),
);
const poolSeconds = (performance.now() - started) / 1000;

let exitCode = 0;
for (const file of failed.sort()) {
	const again = await run([file]);
	if (again.code === 0) {
		console.log(`passed alone, failed in the pool: ${file}`);
		continue;
	}
	exitCode = 1;
	console.log(`FAILED: ${file}\n${again.output}`);
}
slowest.sort((a, b) => b.seconds - a.seconds);
for (const { file, seconds } of slowest.slice(0, 5))
	console.log(`slow: ${seconds.toFixed(0)}s ${file}`);
console.log(
	`test-parallel: ${tests} tests in ${files.length} files, ${workers} workers, ${poolSeconds.toFixed(0)}s, ${exitCode === 0 ? "passed" : "failed"}`,
);
process.exit(exitCode);
