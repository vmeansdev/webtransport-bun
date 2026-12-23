#!/usr/bin/env bun
/**
 * Makes what bindings/swift needs next to its own sources: the generated
 * Swift and an XCFramework of the static library. On a Mac with Xcode.
 *
 * Usage: bun scripts/build-swift-package.ts [--host] [--zip <file>]
 * --host leaves out every platform but this Mac's own. --zip packs the result
 * as a Swift package to unpack next to an app. CARGO picks another cargo.
 */
import {
	cpSync,
	mkdirSync,
	readFileSync,
	rmSync,
	writeFileSync,
} from "node:fs";
import { dirname, join, resolve } from "node:path";
import { parseArgs } from "node:util";
import { ROOT, run, rustc } from "./c-library.ts";

const { values: options } = parseArgs({
	options: {
		host: { type: "boolean", default: false },
		zip: { type: "string" },
	},
});
const target = process.env.CARGO_TARGET_DIR ?? join(ROOT, "target");
const out = join(ROOT, "bindings/swift");
const work = join(target, "swift-package");
const cargo = process.env.CARGO ?? "cargo";
const LIBRARY = "libwebtransport_uniffi";
/** What Package.swift asks for, so that no linker warns. */
const MINIMUM = {
	MACOSX_DEPLOYMENT_TARGET: "13.0",
	IPHONEOS_DEPLOYMENT_TARGET: "16.0",
};

function build(triple: string): string {
	run(
		[
			cargo,
			"build",
			"--locked",
			"--release",
			"-p",
			"webtransport-uniffi",
		].concat(["--target", triple]),
		MINIMUM,
		1_200_000,
	);
	return join(target, triple, "release", `${LIBRARY}.a`);
}

/** One library for several architectures of the same platform. */
function fat(name: string, triples: string[]): string {
	const to = join(work, name, `${LIBRARY}.a`);
	mkdirSync(join(work, name), { recursive: true });
	run(["lipo", "-create", ...triples.map(build), "-output", to]);
	return to;
}

rmSync(work, { recursive: true, force: true });
const libraries = options.host
	? [fat("macos", [rustc("host-tuple")])]
	: [
			fat("macos", ["aarch64-apple-darwin", "x86_64-apple-darwin"]),
			fat("ios", ["aarch64-apple-ios"]),
			fat("ios-simulator", ["aarch64-apple-ios-sim", "x86_64-apple-ios"]),
		];

const generated = join(work, "generated");
run([
	...[cargo, "run", "--locked", "-p", "webtransport-uniffi"],
	...["--features", "bindgen", "--bin", "uniffi-bindgen", "--"],
	...["generate", "--language", "swift", "--no-format"],
	...["--out-dir", generated, libraries[0] as string],
]);
const headers = join(work, "headers");
mkdirSync(headers, { recursive: true });
cpSync(
	join(generated, "webtransport_uniffiFFI.h"),
	join(headers, "webtransport_uniffiFFI.h"),
);
writeFileSync(
	join(headers, "module.modulemap"),
	'module webtransport_uniffiFFI {\n    header "webtransport_uniffiFFI.h"\n    export *\n}\n',
);
const framework = join(out, "WebTransportFFI.xcframework");
rmSync(framework, { recursive: true, force: true });
run([
	...["xcodebuild", "-create-xcframework", "-output", framework],
	...libraries.flatMap((library) => [
		...["-library", library],
		...["-headers", headers],
	]),
]);
const sources = join(out, "Sources/WebTransportBindings");
mkdirSync(sources, { recursive: true });
cpSync(
	join(generated, "webtransport_uniffi.swift"),
	join(sources, "Bindings.swift"),
);
if (options.zip) {
	const zip = resolve(options.zip);
	const root = join(work, "WebTransport");
	mkdirSync(join(root, "Sources"), { recursive: true });
	for (const part of ["Sources", "WebTransportFFI.xcframework", "README.md"]) {
		cpSync(join(out, part), join(root, part), { recursive: true });
	}
	cpSync(join(ROOT, "LICENSE"), join(root, "LICENSE"));
	const manifest = readFileSync(join(out, "Package.swift"), "utf8");
	// The tests need certificates that only the repository makes.
	const packed = manifest.replace(/ {8}\.testTarget\([\s\S]*?\n {8}\),\n/, "");
	if (packed.includes("testTarget")) throw new Error("tests in Package.swift");
	writeFileSync(join(root, "Package.swift"), packed);
	mkdirSync(dirname(zip), { recursive: true });
	rmSync(zip, { force: true });
	run(["ditto", "-c", "-k", "--keepParent", root, zip]);
}
console.log(`ok ${framework}`);
