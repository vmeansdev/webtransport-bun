#!/usr/bin/env bun
/**
 * Fuzzes the C library with crates/ffi/fuzz/calls.c, under the address
 * sanitizer and guided by coverage of the Rust side too.
 *
 * Usage: bun scripts/fuzz-c-api.ts [--seconds=N] [--corpus=DIR] [input...]
 * An input is run alone, to look at what was found. CC must be a clang with
 * libFuzzer, which Apple's is not. What fails is kept in .scratch/c-fuzz.
 */
import { mkdirSync, mkdtempSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { buildLibrary, ROOT, run, rustc } from "./c-library.ts";

const args = process.argv.slice(2);
const option = (name: string) =>
	args.find((arg) => arg.startsWith(`--${name}=`))?.split("=")[1];
const seconds = Number(option("seconds") ?? 60);
if (!Number.isInteger(seconds) || seconds < 1) throw new Error("--seconds");
const inputs = args.filter((arg) => !arg.startsWith("--"));

// What cargo-fuzz passes, for a library that is linked by a C compiler.
const coverage = ["level=4", "inline-8bit-counters", "pc-table"];
const { library, needs } = buildLibrary(
	["--release", "--target", rustc("host-tuple")],
	{
		RUSTC_BOOTSTRAP: "1",
		RUSTFLAGS: [
			"-Zsanitizer=address",
			"-Cdebug-assertions",
			"-Cpasses=sancov-module",
			...coverage.map((one) => `-Cllvm-args=-sanitizer-coverage-${one}`),
		].join(" "),
	},
);
const work = mkdtempSync(join(tmpdir(), "wt-c-fuzz-"));
const found = join(ROOT, ".scratch/c-fuzz/");
mkdirSync(found, { recursive: true });
try {
	const program = join(work, "calls");
	run([
		...[process.env.CC ?? "clang", "-std=c11", "-g", "-O1", "-pthread"],
		...["-fsanitize=fuzzer,address,undefined", "-fno-sanitize-recover=all"],
		...["-Wall", "-Wextra", "-Werror", "-Icrates/ffi/include", "-o", program],
		...["crates/ffi/fuzz/calls.c", "crates/ffi/conformance/harness.c"],
		...[library, ...needs],
	]);
	const corpus = option("corpus") ?? join(work, "corpus");
	mkdirSync(corpus, { recursive: true });
	const fuzz = [
		...[`-max_total_time=${seconds}`, "-max_len=1024", "-len_control=0"],
		// Looked for at the end. After every input it takes most of the time.
		"-detect_leaks=0",
		...["-timeout=60", "-rss_limit_mb=4096", "-print_final_stats=1"],
		`-artifact_prefix=${found}`,
	];
	const done = Bun.spawnSync(
		[program, ...(inputs.length > 0 ? inputs : [...fuzz, corpus])],
		{
			cwd: ROOT,
			stdout: "inherit",
			stderr: "inherit",
			timeout: (seconds + 240) * 1000,
		},
	);
	if (done.exitCode !== 0) process.exit(1);
} finally {
	rmSync(work, { recursive: true, force: true });
}
