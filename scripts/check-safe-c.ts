#!/usr/bin/env bun
/**
 * Checks the C headers and the C example with Safe C, a Clang that knows about
 * ownership and bounds, and that it still refuses the mistakes in
 * crates/ffi/safe-c. It builds nothing we ship. The compiler is pinned; set
 * SAFECC to use one that is already there.
 */
import { createHash } from "node:crypto";
import { existsSync, mkdirSync, renameSync, rmSync } from "node:fs";
import { basename, join, resolve } from "node:path";

const ROOT = resolve(import.meta.dir, "..");
const VERSION = "0.5.26";
/** By platform: the archive's name and SHA-256. */
const ARCHIVES: Record<string, [string, string]> = {
	"darwin-arm64": [
		"safe-c-macos-arm64",
		"01c8dc4df0538459408154208a684a2ba49556a5561e26f94a0c8d18aece1c14",
	],
	"linux-arm64": [
		"safe-c-linux-arm64",
		"8c0aaa0d7a8e6c1e16e4b8b91360c4c23b016389d63637d82a98f58d235bfdeb",
	],
	"linux-x64": [
		"safe-c-linux-x86_64",
		"589a3a3b08f87fa06cacabaf97b9c27a78ba32c41bac2e07923e2f3f9c4c8977",
	],
};
/** What each file must be refused for: part of the message or its code. */
const REFUSED: Record<string, RegExp> = {
	"leak.c": /SC0004/,
	"use_after_release.c": /SC0001/,
	"overrun.c": /count value of 40 always fails/,
};

async function compiler(): Promise<string> {
	if (process.env.SAFECC) return process.env.SAFECC;
	const archive = ARCHIVES[`${process.platform}-${process.arch}`];
	if (!archive) throw new Error("there is no Safe C for this platform");
	const [name, wanted] = archive;
	const home = join(ROOT, "target", `safe-c-${VERSION}`);
	const safecc = join(home, name, "bin", "safecc");
	if (existsSync(safecc)) return safecc;
	const url = `https://github.com/safe-c-project/safe-c/releases/download/safe-c-v${VERSION}/${name}.tar.gz`;
	const response = await fetch(url, { signal: AbortSignal.timeout(300_000) });
	if (!response.ok) throw new Error(`${url}: ${response.status}`);
	const bytes = new Uint8Array(await response.arrayBuffer());
	const got = createHash("sha256").update(bytes).digest("hex");
	if (got !== wanted) throw new Error(`${name} has SHA-256 ${got}`);
	const partial = `${home}.partial`;
	rmSync(partial, { recursive: true, force: true });
	mkdirSync(partial, { recursive: true });
	const unpacked = Bun.spawnSync(["tar", "xzf", "-", "-C", partial], {
		stdin: bytes,
		stderr: "inherit",
	});
	if (unpacked.exitCode !== 0) throw new Error("the archive is broken");
	rmSync(home, { recursive: true, force: true });
	renameSync(partial, home);
	return safecc;
}

const safecc = await compiler();

function check(file: string): { accepted: boolean; said: string } {
	const done = Bun.spawnSync(
		[
			...[safecc, "-std=c11", "-fsyntax-only", "-Wall", "-Wextra", "-Werror"],
			...["-Icrates/ffi/include", file],
		],
		{ cwd: ROOT, stdout: "ignore", stderr: "pipe", timeout: 60_000 },
	);
	return { accepted: done.exitCode === 0, said: done.stderr.toString() };
}

let failures = 0;
function report(good: boolean, what: string, said: string): void {
	console.log(`${good ? "ok" : "FAILED"} ${what}`);
	if (good) return;
	failures += 1;
	console.error(said);
}

const examples = [...new Bun.Glob("examples/c/*.c").scanSync(ROOT)].sort();
if (examples.length === 0) throw new Error("no examples to check");
for (const file of examples) {
	const { accepted, said } = check(file);
	report(accepted, file, said);
}
const headers = check("crates/ffi/safe-c/headers.c");
report(headers.accepted, "headers", headers.said);
const wrong = new Bun.Glob("crates/ffi/safe-c/*.c").scanSync(ROOT);
for (const file of [...wrong].sort()) {
	const name = basename(file);
	if (name === "headers.c") continue;
	const reason = REFUSED[name];
	if (!reason) throw new Error(`${file} has no reason to be refused`);
	const { accepted, said } = check(file);
	report(!accepted && reason.test(said), `${file} is refused`, said);
}
process.exit(failures === 0 ? 0 : 1);
