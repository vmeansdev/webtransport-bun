#!/usr/bin/env bun
/**
 * Builds the C library and runs the C conformance program against it, linked
 * statically. Usage: bun scripts/test-c-api.ts [--release]
 * [--sanitize=address|thread] [group]. CC and CARGO pick other tools.
 */
import { createHash, X509Certificate } from "node:crypto";
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";

const ROOT = resolve(import.meta.dir, "..");
const RUN_LIMIT_MS = 300_000;
const args = process.argv.slice(2);
const release = args.includes("--release");
const sanitize = args.find((a) => a.startsWith("--sanitize="))?.split("=")[1];
const group = args.filter((a) => !a.startsWith("--"));

function run(command: string[], env: Record<string, string> = {}): string {
	const done = Bun.spawnSync(command, {
		cwd: ROOT,
		env: { ...process.env, ...env },
		stdout: "pipe",
		stderr: "inherit",
		timeout: RUN_LIMIT_MS,
	});
	const out = done.stdout.toString();
	if (done.exitCode !== 0) {
		console.error(out);
		console.error(
			`failed (${done.exitCode ?? done.signalCode}): ${command[0]}`,
		);
		process.exit(1);
	}
	return out;
}

/** The static library, and the system libraries it says it needs. */
function build(): { library: string; needs: string[] } {
	const cargo = [process.env.CARGO ?? "cargo", "rustc", "--locked"];
	const profile = release ? ["--release"] : [];
	const crate = ["-p", "webtransport-ffi", "--crate-type", "staticlib"];
	const out = run([...cargo, ...profile, ...crate, "--message-format=json"]);
	const libraries = out
		.split("\n")
		.filter((line) => line.startsWith("{"))
		.map((line) => JSON.parse(line))
		.filter((m) => m.reason === "compiler-artifact")
		.filter((m) => m.target.name === "webtransport")
		.flatMap((m) => m.filenames as string[])
		.filter((name) => /\.(a|lib)$/.test(name));
	const library = libraries.at(-1);
	if (!library) throw new Error("cargo built no static library");
	const needs =
		process.platform === "darwin"
			? ["-framework", "CoreFoundation", "-framework", "Security", "-liconv"]
			: ["-lpthread", "-ldl", "-lm", "-lgcc_s"];
	return { library, needs };
}

/** Two self-signed certificates, and the first one's SHA-256. */
function certificates(directory: string): void {
	for (const name of ["one", "two"]) {
		run([
			...["openssl", "req", "-x509", "-nodes", "-days", "10"],
			...["-newkey", "ec", "-pkeyopt", "ec_paramgen_curve:prime256v1"],
			...["-keyout", join(directory, `${name}.key`)],
			...["-out", join(directory, `${name}.pem`)],
			...["-subj", `/CN=${name}.test`],
			...["-addext", `subjectAltName=DNS:${name}.test,IP:127.0.0.1`],
			...["-addext", "basicConstraints=critical,CA:FALSE"],
		]);
	}
	const cert = new X509Certificate(readFileSync(join(directory, "one.pem")));
	const hash = createHash("sha256").update(cert.raw).digest();
	writeFileSync(join(directory, "one.sha256"), hash);
}

const { library, needs } = build();
const work = mkdtempSync(join(tmpdir(), "wt-c-api-"));
try {
	certificates(work);
	const program = join(work, "conformance");
	const sources = [
		...new Bun.Glob("crates/ffi/conformance/*.c").scanSync(ROOT),
	].sort();
	run([
		...[process.env.CC ?? "cc", "-std=c11", "-g", "-O1", "-pthread"],
		...["-Wall", "-Wextra", "-Werror", "-pedantic"],
		...(sanitize ? [`-fsanitize=${sanitize}`] : []),
		...["-Icrates/ffi/include", "-o", program],
		...sources,
		library,
		...needs,
	]);
	process.stdout.write(run([program, ...group], { WT_CERTS: work }));
} finally {
	rmSync(work, { recursive: true, force: true });
}
