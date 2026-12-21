// Side-effect-free Rust toolchain binding helper shared by
// scripts/build-native.ts and the repo-gate tests. A Homebrew rustc ahead of
// rustup on PATH selected the wrong rustc/sysroot even through
// `rustup run <version> cargo`, so builds must resolve rustup's own absolute
// tool paths for the pinned toolchain and hand every scoped subprocess a
// bound PATH plus explicit RUSTC/RUSTDOC. Nothing here runs at import time;
// tools are resolved per call so tests can bind fixture shims without a real
// Rust installation.

import { spawnSync } from "node:child_process";
import { existsSync } from "node:fs";
import { dirname, isAbsolute, join } from "node:path";

export const EXACT_RELEASE_VERSION = /^\d+\.\d+\.\d+(?:-[0-9A-Za-z.-]+)?$/;

export type PathEnv = Record<string, string | undefined>;

export function canonicalPathKey(platform: string = process.platform): string {
	return platform === "win32" ? "Path" : "PATH";
}

// Manual PATH scan: Bun.which also consults ambient PATH state, so binding
// must resolve strictly against the supplied PATH value.
export function locateInPath(
	name: string,
	pathValue: string,
	platform: string = process.platform,
): string | null {
	const separator = platform === "win32" ? ";" : ":";
	const extensions = platform === "win32" ? [".exe", ".cmd", ".bat", ""] : [""];
	for (const dir of pathValue.split(separator)) {
		if (!dir) continue;
		for (const ext of extensions) {
			const candidate = join(dir, name + ext);
			if (existsSync(candidate)) return candidate;
		}
	}
	return null;
}

// PATH-like key handling is platform-strict: only the exact uppercase PATH
// counts on POSIX (a `Path` key stays untouched); Windows collapses the
// case-insensitive spellings to the canonical `Path`. Different values under
// different spellings are hostile input, not something to silently merge.
// Returns the surviving PATH value, or null when no such key exists.
export function normalizePathEnv(
	env: PathEnv,
	platform: string = process.platform,
): string | null {
	if (platform !== "win32") {
		return env.PATH ?? null;
	}
	const keep = canonicalPathKey(platform);
	const variants = Object.keys(env).filter((k) => k.toLowerCase() === "path");
	if (variants.length === 0) return null;
	const values = new Set(variants.map((k) => env[k] ?? ""));
	if (values.size > 1) {
		throw new Error(
			`conflicting PATH-like environment keys: ${[...variants].sort().join(", ")}`,
		);
	}
	const value = values.values().next().value ?? "";
	for (const k of variants) delete env[k];
	env[keep] = value;
	return value;
}

// Windows environment keys are case-insensitive: drop every spelling of the
// key before setting the canonical uppercase form, so a stray `Rustc`-style
// variable cannot shadow the bound value. POSIX keys are exact.
function setEnvKey(
	env: Record<string, string>,
	name: "PATH" | "Path" | "RUSTC" | "RUSTDOC" | "RUSTUP_TOOLCHAIN",
	value: string,
	platform: string,
): void {
	if (platform === "win32") {
		for (const key of Object.keys(env)) {
			if (key.toLowerCase() === name.toLowerCase()) delete env[key];
		}
	} else {
		delete env[name];
	}
	env[name] = value;
}

function findEnvKey(
	env: Record<string, string>,
	name: string,
	platform: string,
): string | undefined {
	if (platform !== "win32") return env[name];
	for (const key of Object.keys(env)) {
		if (key.toLowerCase() === name.toLowerCase()) return env[key];
	}
	return undefined;
}

export type BoundToolchain = {
	rustup: string;
	rustc: string;
	cargo: string;
	rustdoc: string;
	wrapper: string | null;
	env: Record<string, string>;
};

// Resolve rustup's absolute rustc/cargo/rustdoc for the exact pinned
// toolchain, then verify every tool with token-exact `--version` equality
// (a tool reporting 1.100.10 or 1.100.1-nightly is NOT 1.100.1) before any
// cargo metadata/clean/build runs. When RUSTC_WRAPPER is set it must be
// resolvable on the bound PATH and actually invoked with the selected
// compiler: the wrapper probe runs `<wrapper> <absolute-rustc> --version`
// under the bound environment, the probe process must succeed and answer the
// pinned version, proving the wrapper receives the chosen compiler (wrappers
// are preserved, never removed). The returned env prepends the selected
// toolchain's bin dir to PATH and sets RUSTC, RUSTDOC and RUSTUP_TOOLCHAIN;
// all probes are bounded by a timeout so no check can hang a CI job.
export function bindReleaseToolchain(input: {
	version: string;
	env: PathEnv;
	cwd: string;
	platform?: string;
}): BoundToolchain {
	const platform = input.platform ?? process.platform;
	const version = input.version;
	if (!version) {
		throw new Error(
			"Rust toolchain version is empty; expected an exact release version",
		);
	}
	if (!EXACT_RELEASE_VERSION.test(version)) {
		throw new Error(
			`Rust toolchain must be an exact release version, got ${version}`,
		);
	}
	const env: Record<string, string> = {};
	for (const [key, value] of Object.entries(input.env)) {
		if (value !== undefined) env[key] = value;
	}
	const pathKey = canonicalPathKey(platform);
	const pathValue = normalizePathEnv(env, platform) ?? "";
	const probe = (argv: string[], probeEnv: Record<string, string>) => {
		const result = spawnSync(argv[0] ?? "", argv.slice(1), {
			cwd: input.cwd,
			env: probeEnv,
			encoding: "utf8",
			timeout: 5000,
			windowsHide: true,
		});
		return {
			ok: !result.error && result.status === 0,
			out: (result.stdout ?? "").toString(),
		};
	};
	const firstTokenLine = (out: string) => out.trim().split(/\r?\n/)[0] ?? "";
	const rustup = locateInPath("rustup", pathValue, platform);
	if (!rustup) {
		throw new Error(
			`rustup is required to pin Rust ${version}; install rustup and 'rustup toolchain install ${version}'`,
		);
	}
	const rustupVersion = probe([rustup, "--version"], env);
	if (
		!rustupVersion.ok ||
		!/^rustup \d+\.\d+\.\d+/.test(firstTokenLine(rustupVersion.out))
	) {
		throw new Error(
			`rustup at ${rustup} is not usable (rustup --version did not report a rustup version)`,
		);
	}
	const tools = {} as Record<"rustc" | "cargo" | "rustdoc", string>;
	for (const tool of ["rustc", "cargo", "rustdoc"] as const) {
		const located = probe([rustup, "which", "--toolchain", version, tool], env);
		const toolPath = located.out.trim();
		if (
			!located.ok ||
			!toolPath ||
			!isAbsolute(toolPath) ||
			!existsSync(toolPath)
		) {
			throw new Error(
				`rustup which --toolchain ${version} ${tool} did not resolve to an installed path; run 'rustup toolchain install ${version}'`,
			);
		}
		tools[tool] = toolPath;
	}
	const bound: Record<string, string> = { ...env };
	const separator = platform === "win32" ? ";" : ":";
	const binDir = dirname(tools.cargo);
	setEnvKey(
		bound,
		pathKey as "PATH" | "Path",
		pathValue ? `${binDir}${separator}${pathValue}` : binDir,
		platform,
	);
	setEnvKey(bound, "RUSTUP_TOOLCHAIN", version, platform);
	setEnvKey(bound, "RUSTC", tools.rustc, platform);
	setEnvKey(bound, "RUSTDOC", tools.rustdoc, platform);
	for (const tool of ["rustc", "cargo", "rustdoc"] as const) {
		const result = probe([tools[tool], "--version"], bound);
		const line = firstTokenLine(result.out);
		const tokens = line.split(/\s+/);
		// Token-exact AND the process must succeed (a failing tool can still
		// print plausible stdout): `rustc 1.100.10 ...` and
		// `rustc 1.100.1-nightly ...` must not pass for a pinned 1.100.1.
		if (!result.ok || tokens[0] !== tool || tokens[1] !== version) {
			throw new Error(
				`${tool} version mismatch: expected ${version}, got ${line || "unknown"}`,
			);
		}
	}
	let wrapper: string | null = null;
	const wrapperValue = findEnvKey(bound, "RUSTC_WRAPPER", platform);
	if (wrapperValue) {
		wrapper =
			isAbsolute(wrapperValue) || existsSync(wrapperValue)
				? wrapperValue
				: locateInPath(wrapperValue, bound[pathKey] ?? pathValue, platform);
		if (!wrapper) {
			throw new Error(
				`RUSTC_WRAPPER ${wrapperValue} is not resolvable on the bound PATH`,
			);
		}
		// Invoke the wrapper exactly as cargo will: the absolute selected
		// compiler as the first argument.
		const result = probe([wrapper, tools.rustc, "--version"], bound);
		const line = firstTokenLine(result.out);
		const tokens = line.split(/\s+/);
		if (!result.ok || tokens[0] !== "rustc" || tokens[1] !== version) {
			throw new Error(
				`RUSTC_WRAPPER ${wrapperValue} did not select Rust ${version}, got ${line || "unknown"}`,
			);
		}
	}
	return { rustup, ...tools, wrapper, env: bound };
}
