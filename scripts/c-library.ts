/**
 * Builds the static C library for the programs that test it. CARGO picks
 * another cargo.
 */
import { resolve } from "node:path";

export const ROOT = resolve(import.meta.dir, "..");

/** Runs a command and gives its output; ends the process if it fails. */
export function run(
	command: string[],
	env: Record<string, string> = {},
	limitMs = 300_000,
): string {
	const done = Bun.spawnSync(command, {
		cwd: ROOT,
		env: { ...process.env, ...env },
		stdout: "pipe",
		stderr: "inherit",
		timeout: limitMs,
	});
	const out = done.stdout.toString();
	if (done.exitCode !== 0) {
		console.error(out.replace(/^\{.*\n/gm, ""));
		console.error(
			`failed (${done.exitCode ?? done.signalCode}): ${command[0]}`,
		);
		process.exit(1);
	}
	return out;
}

/** What `rustc --print` says. */
export function rustc(what: string): string {
	return run(["rustc", "--print", what]).trim();
}

/** The static library, and the system libraries a C program needs with it. */
export function buildLibrary(
	flags: string[],
	env: Record<string, string> = {},
): { library: string; needs: string[] } {
	const out = run(
		[
			...[process.env.CARGO ?? "cargo", "rustc", "--locked"],
			...["-p", "webtransport-ffi", "--crate-type", "staticlib"],
			...[...flags, "--message-format=json-render-diagnostics"],
		],
		env,
	);
	const library = out
		.split("\n")
		.filter((line) => line.startsWith("{"))
		.map((line) => JSON.parse(line))
		.filter((m) => m.reason === "compiler-artifact")
		.filter((m) => m.target.name === "webtransport")
		.flatMap((m) => m.filenames as string[])
		.filter((name) => /\.(a|lib)$/.test(name))
		.at(-1);
	if (!library) throw new Error("cargo built no static library");
	const needs =
		process.platform === "darwin"
			? ["-framework", "CoreFoundation", "-framework", "Security", "-liconv"]
			: ["-lpthread", "-ldl", "-lm", "-lgcc_s"];
	return { library, needs };
}
