#!/usr/bin/env bun
/**
 * Builds the C library for release and packs it with its headers, pkg-config
 * and CMake files into <out>/webtransport-c-<name>.tar.gz. Then unpacks that
 * archive elsewhere and builds and runs examples/c against it, both ways of
 * linking.
 *
 * Usage: bun scripts/package-c-library.ts --name <name> [--target <triple>]
 *   [--version <v>] [--out <dir>] [--no-run]
 *
 * `--no-run` is for a target this machine cannot run. CARGO picks another
 * cargo.
 */
import {
	cpSync,
	mkdirSync,
	mkdtempSync,
	readFileSync,
	rmSync,
	symlinkSync,
	writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import { basename, dirname, join, resolve } from "node:path";
import { parseArgs } from "node:util";

const ROOT = resolve(import.meta.dir, "..");
const RUN_LIMIT_MS = 900_000;

const { values: options } = parseArgs({
	options: {
		name: { type: "string" },
		target: { type: "string" },
		version: { type: "string" },
		out: { type: "string", default: "dist/c" },
		"no-run": { type: "boolean", default: false },
	},
});

function run(
	command: string[],
	env: Record<string, string> = {},
	cwd = ROOT,
): { out: string; err: string } {
	const done = Bun.spawnSync(command, {
		cwd,
		env: { ...process.env, ...env },
		stdout: "pipe",
		stderr: "pipe",
		timeout: RUN_LIMIT_MS,
	});
	const [out, err] = [done.stdout.toString(), done.stderr.toString()];
	if (done.exitCode !== 0) {
		throw new Error(`${command.join(" ")} failed:\n${out}\n${err}`);
	}
	return { out, err };
}

const target =
	options.target || run(["rustc", "--print", "host-tuple"]).out.trim();
const name = options.name || target;
const packageJson = join(ROOT, "packages/webtransport/package.json");
const version = (
	options.version || JSON.parse(readFileSync(packageJson, "utf8")).version
).replace(/^v/, "");
if (!/^\d+\.\d+\.\d+([-.][0-9A-Za-z.-]+)?$/.test(version)) {
	throw new Error(`not a version: ${version}`);
}
const header = readFileSync(
	join(ROOT, "crates/ffi/include/webtransport.h"),
	"utf8",
);
/** Programs built for one major version of the ABI load only that one. */
const abi = /#define WT_ABI_VERSION \((\d+)u << 16\)/.exec(header)?.[1];
if (!abi) throw new Error("webtransport.h has no plain ABI version");

type System = "darwin" | "linux" | "windows";
const system: System = target.includes("darwin")
	? "darwin"
	: target.includes("windows")
		? "windows"
		: "linux";

/** What the shared library calls itself, which is what programs look for. */
const shared = {
	darwin: `libwebtransport.${abi}.dylib`,
	linux: `libwebtransport.so.${abi}`,
	windows: "webtransport.dll",
}[system];
const staticName =
	system === "windows" ? "webtransport_static.lib" : "libwebtransport.a";

/** Cargo's files, and the system libraries the static one needs. */
function build(): { files: string[]; needs: string[] } {
	const link = {
		darwin: [`-Clink-arg=-Wl,-install_name,@rpath/${shared}`],
		linux: [`-Clink-arg=-Wl,-soname,${shared}`],
		windows: [],
	}[system];
	const { out, err } = run(
		[
			...[process.env.CARGO ?? "cargo", "rustc", "--locked", "--release"],
			...["-p", "webtransport-ffi", "--crate-type", "cdylib,staticlib"],
			...(options.target ? ["--target", target] : []),
			"--message-format=json-render-diagnostics",
			...["--", ...link, "-Cstrip=debuginfo", "--print=native-static-libs"],
		],
		// A colour code would end up in the name of the last library.
		{ CARGO_TERM_COLOR: "never" },
	);
	const files = out
		.split("\n")
		.filter((line) => line.startsWith("{"))
		.map((line) => JSON.parse(line))
		.filter((m) => m.reason === "compiler-artifact")
		.filter((m) => m.target.name === "webtransport")
		.flatMap((m) => m.filenames as string[]);
	const said = /native-static-libs: (.*)/.exec(err)?.[1];
	if (!said) throw new Error("rustc did not say what the static library needs");
	// The compiler links its own C library, which `/defaultlib` names.
	const words = said.split(/\s+/).filter((w) => w && !w.startsWith("/"));
	const needs: string[] = [];
	for (let at = 0; at < words.length; at++) {
		const word = words[at] as string;
		const need =
			word === "-framework" ? `${word} ${words[++at] as string}` : word;
		if (!needs.includes(need)) needs.push(need);
	}
	return { files, needs };
}

/** Fills `@NAME@` in a template of crates/ffi/package. */
function fill(template: string, to: string, needs: string[]): void {
	const words: Record<string, string> = {
		VERSION: version,
		ABI: abi as string,
		SHARED: system === "windows" ? `bin/${shared}` : `lib/${shared}`,
		IMPORT: system === "windows" ? "lib/webtransport.lib" : "",
		STATIC: `lib/${staticName}`,
		NEEDS: needs.join(" "),
		CMAKE_NEEDS: needs.map((need) => `"${need}"`).join(" "),
	};
	const text = readFileSync(join(ROOT, "crates/ffi/package", template), "utf8");
	const filled = text.replace(/@([A-Z_]+)@/g, (_, word: string) => {
		const value = words[word];
		if (value === undefined) throw new Error(`${template}: @${word}@`);
		return value;
	});
	mkdirSync(dirname(to), { recursive: true });
	writeFileSync(to, filled);
}

function assemble(into: string): void {
	const { files, needs } = build();
	const take = (ending: string, to: string) => {
		const found = files.filter((file) => basename(file).endsWith(ending));
		if (found.length !== 1) throw new Error(`cargo built ${files.join(", ")}`);
		cpSync(found[0] as string, join(into, to));
	};
	for (const directory of ["include", "lib", "share/webtransport"]) {
		mkdirSync(join(into, directory), { recursive: true });
	}
	for (const one of ["webtransport.h", "webtransport_experimental.h"]) {
		cpSync(join(ROOT, "crates/ffi/include", one), join(into, "include", one));
	}
	if (system === "windows") {
		mkdirSync(join(into, "bin"));
		take(".dll", `bin/${shared}`);
		take(".dll.lib", "lib/webtransport.lib");
		take("webtransport.lib", `lib/${staticName}`);
	} else {
		const ending = system === "darwin" ? ".dylib" : ".so";
		take(ending, `lib/${shared}`);
		take(".a", `lib/${staticName}`);
		symlinkSync(shared, join(into, "lib", `libwebtransport${ending}`));
		fill("webtransport.pc", join(into, "lib/pkgconfig/webtransport.pc"), needs);
	}
	for (const one of ["config", "config-version"]) {
		const file = `webtransport-${one}.cmake`;
		fill(file, join(into, "lib/cmake/webtransport", file), needs);
	}
	cpSync(join(ROOT, "LICENSE"), join(into, "LICENSE"));
	cpSync(
		join(ROOT, "docs/C_API.md"),
		join(into, "share/webtransport/C_API.md"),
	);
	cpSync(join(ROOT, "examples/c"), join(into, "share/webtransport/example"), {
		recursive: true,
	});
}

/** Builds and runs the example the way a user of the archive would. */
function tryOut(archive: string, work: string): void {
	const unpacked = join(work, "elsewhere");
	mkdirSync(unpacked);
	cpSync(archive, join(unpacked, "c.tar.gz"));
	run(["tar", "-xzf", "c.tar.gz"], {}, unpacked);
	const root = join(unpacked, basename(archive, ".tar.gz"));
	const example = join(root, "share/webtransport/example");
	const built = join(work, "built");
	const cross =
		system === "darwin"
			? [
					`-DCMAKE_OSX_ARCHITECTURES=${target.startsWith("x86_64") ? "x86_64" : "arm64"}`,
				]
			: [];
	run([
		...["cmake", "-S", example, "-B", built, ...cross],
		...[`-DCMAKE_PREFIX_PATH=${root}`, "-DCMAKE_BUILD_TYPE=Release"],
	]);
	run(["cmake", "--build", built, "--config", "Release"]);
	const programs = ["echo", "echo_static"].map((program) =>
		system === "windows"
			? join(built, "Release", `${program}.exe`)
			: join(built, program),
	);
	if (system !== "windows" && Bun.which("pkg-config") && !options.target) {
		const pc = (...what: string[]) =>
			run(["pkg-config", ...what, "webtransport"], {
				PKG_CONFIG_PATH: join(root, "lib/pkgconfig"),
			})
				.out.trim()
				.split(/\s+/);
		const program = join(built, "echo_pc");
		run([
			...["cc", "-o", program, join(example, "echo.c")],
			...[...pc("--cflags", "--libs"), `-Wl,-rpath,${join(root, "lib")}`],
		]);
		programs.push(program);
	}
	if (options["no-run"]) return;
	const path = `${join(root, "bin")};${process.env.PATH}`;
	for (const program of programs) {
		const { out } = run([program], system === "windows" ? { PATH: path } : {});
		if (out.trim() !== "hello") throw new Error(`${program} said: ${out}`);
		console.log(`ok ${basename(program)}`);
	}
}

const work = mkdtempSync(join(tmpdir(), "wt-c-package-"));
try {
	const directory = `webtransport-c-${name}`;
	assemble(join(work, directory));
	const out = resolve(ROOT, options.out);
	mkdirSync(out, { recursive: true });
	const archive = join(out, `${directory}.tar.gz`);
	// Whoever packs it is nobody's business. GNU tar and bsdtar differ here.
	const gnu = run(["tar", "--version"]).out.includes("GNU");
	const nobody = gnu
		? ["--owner=0", "--group=0", "--numeric-owner"]
		: ["--uid", "0", "--gid", "0", "--uname", "", "--gname", ""];
	// Names without a drive letter: GNU tar takes that for another machine.
	const packed = `${directory}.tar.gz`;
	run(["tar", ...nobody, "-czf", packed, directory], {}, work);
	cpSync(join(work, packed), archive);
	tryOut(archive, work);
	console.log(archive);
} finally {
	rmSync(work, { recursive: true, force: true });
}
