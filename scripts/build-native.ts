#!/usr/bin/env bun

import { existsSync, readFileSync, realpathSync } from "node:fs";
import { isAbsolute, relative, resolve } from "node:path";
import { bindReleaseToolchain } from "./rust-toolchain-bind.ts";

type ReleaseToolchainPolicy = { rust?: unknown };

const root = resolve(import.meta.dir, "..");
const policyPath = resolve(root, ".github", "release-toolchain.json");
const policy = JSON.parse(
	readFileSync(policyPath, "utf8"),
) as ReleaseToolchainPolicy;
const exactVersion = /^\d+\.\d+\.\d+(?:-[0-9A-Za-z.-]+)?$/;

if (
	!Array.isArray(policy.rust) ||
	policy.rust.length !== 1 ||
	typeof policy.rust[0] !== "string" ||
	!exactVersion.test(policy.rust[0])
) {
	throw new Error(
		`${policyPath} must declare exactly one exact Rust release toolchain`,
	);
}

const rustToolchain = policy.rust[0];
// A Homebrew rustc ahead of rustup on PATH selected the wrong rustc/sysroot
// even via `rustup run VERSION cargo`. Bind the pinned toolchain before any
// cargo work below: absolute rustup-resolved tools, exact version checks, the
// selected bin dir prepended to PATH plus explicit RUSTC/RUSTDOC; wrappers
// such as sccache are kept and verified to receive the selected compiler.
const bind = bindReleaseToolchain({
	version: rustToolchain,
	env: process.env,
	cwd: root,
});

const napiCliDir = resolve(root, "node_modules", "@napi-rs", "cli");
const napiCliPackage = JSON.parse(
	readFileSync(resolve(napiCliDir, "package.json"), "utf8"),
) as { bin?: Record<string, string> };
const napiCliBin = napiCliPackage.bin?.napi;
if (typeof napiCliBin !== "string") {
	throw new Error(
		`${napiCliDir} must provide the pinned @napi-rs/cli napi binary. Run bun install.`,
	);
}

// A target dir outside this checkout (build.target-dir, CARGO_TARGET_DIR) may
// be shared with other checkouts. Cargo fingerprints the addon crate by its
// path relative to the workspace, which is the same in every checkout, so a
// checkout whose sources are older than another checkout's last build counts
// as fresh and would get that checkout's addon. Recompile the addon crate
// then; its dependencies stay cached. A target dir inside the checkout is
// this checkout's alone and keeps cargo's incremental build.
const cargo = [bind.cargo];
const metadata = Bun.spawnSync(
	[...cargo, "metadata", "--format-version", "1", "--no-deps"],
	{ cwd: root, env: bind.env, stdout: "pipe", stderr: "inherit" },
);
if (!metadata.success) process.exit(metadata.exitCode ?? 1);
const { target_directory: targetDir } = JSON.parse(
	metadata.stdout.toString(),
) as { target_directory: string };
// Match the native build target, including an explicit Cargo cross target.
const target =
	process.env.CARGO_BUILD_TARGET ??
	(() => {
		const probe = Bun.spawnSync([bind.rustc, "-vV"], {
			env: bind.env,
		});
		if (!probe.success)
			throw new Error("Unable to determine the Rust build target");
		return /^host: (.+)$/m.exec(probe.stdout.toString())?.[1]?.trim();
	})();
const profile =
	target === "aarch64-unknown-linux-gnu" ? "native-compact" : "release";
const real = (path: string) => (existsSync(path) ? realpathSync(path) : path);
const fromRoot = relative(real(root), real(targetDir));
if (fromRoot.startsWith("..") || isAbsolute(fromRoot)) {
	const clean = Bun.spawnSync(
		[
			...cargo,
			"clean",
			"--profile",
			profile,
			"-p",
			"native",
			"-p",
			"webtransport-core",
		],
		{ cwd: root, env: bind.env, stdout: "inherit", stderr: "inherit" },
	);
	if (!clean.success) process.exit(clean.exitCode ?? 1);
}

const child = Bun.spawn(
	[
		"rustup",
		"run",
		rustToolchain,
		"bun",
		resolve(napiCliDir, napiCliBin),
		"build",
		"--cwd",
		"crates/native",
		"--platform",
		"--profile",
		profile,
	],
	{
		cwd: root,
		env: bind.env,
		stdin: "inherit",
		stdout: "inherit",
		stderr: "inherit",
	},
);

const exitCode = await child.exited;
if (exitCode !== 0) process.exit(exitCode);
