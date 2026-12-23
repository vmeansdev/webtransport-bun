#!/usr/bin/env bun
/**
 * Makes what bindings/python needs next to its own sources, the generated
 * module and the library, and packs a wheel into bindings/python/dist.
 *
 * Usage: bun scripts/build-python-package.ts [--no-wheel] [--platform <tag>]
 * --platform names the wheel's platform where it is not plain from this
 * machine: on Linux it is the oldest glibc the build may need. CARGO picks
 * another cargo, PYTHON another interpreter.
 */
import { cpSync, rmSync } from "node:fs";
import { join } from "node:path";
import { parseArgs } from "node:util";
import { ROOT, run } from "./c-library.ts";

const { values: options } = parseArgs({
	options: {
		"no-wheel": { type: "boolean", default: false },
		platform: { type: "string" },
	},
});
const MACOS = "11.0";
const target = process.env.CARGO_TARGET_DIR ?? join(ROOT, "target");
const cargo = process.env.CARGO ?? "cargo";
const python = process.env.PYTHON ?? "python3";
const here = join(ROOT, "bindings/python");
const sources = join(here, "src/webtransport_native");

function platform(): string {
	if (options.platform) return options.platform;
	const arm = process.arch === "arm64";
	if (process.platform === "darwin") {
		return `macosx_${MACOS.replace(".", "_")}_${arm ? "arm64" : "x86_64"}`;
	}
	if (process.platform === "win32") return arm ? "win_arm64" : "win_amd64";
	return `linux_${arm ? "aarch64" : "x86_64"}`;
}

const [prefix, suffix] = { darwin: ["lib", "dylib"], win32: ["", "dll"] }[
	process.platform as string
] ?? ["lib", "so"];
const library = `${prefix}webtransport_uniffi.${suffix}`;
const built = join(target, "release", library);
run(
	[cargo, "build", "--locked", "--release", "-p", "webtransport-uniffi"],
	{ MACOSX_DEPLOYMENT_TARGET: MACOS },
	1_200_000,
);
const generated = join(target, "python-package");
run([
	...[cargo, "run", "--locked", "-p", "webtransport-uniffi"],
	...["--features", "bindgen", "--bin", "uniffi-bindgen", "--"],
	...["generate", "--language", "python", "--no-format"],
	...["--out-dir", generated, built],
]);
cpSync(join(generated, "webtransport_uniffi.py"), join(sources, "_ffi.py"));
cpSync(built, join(sources, library));
if (!options["no-wheel"]) {
	const dist = join(here, "dist");
	rmSync(dist, { recursive: true, force: true });
	run([python, "-m", "pip", "wheel", "--no-deps", "-w", dist, here], {
		WT_WHEEL_PLATFORM: platform(),
	});
}
console.log(`ok ${here}`);
