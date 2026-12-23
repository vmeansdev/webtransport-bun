#!/usr/bin/env bun
/**
 * Builds the C library and runs the C conformance program and the C example
 * against it, linked statically. Usage: bun scripts/test-c-api.ts [--release]
 * [--sanitize=address|thread] [--interop] [group]. CC and CARGO pick other
 * tools.
 *
 * `--interop` runs crates/ffi/interop/peer.c against the Bun package instead,
 * each as the server and as the client. Build the addon first.
 *
 * `thread` works on Linux and also instruments the library and Rust's own,
 * which needs `rustup component add rust-src`. Without that every lock taken
 * in Rust would look like a race.
 */
import { createHash, X509Certificate } from "node:crypto";
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { interoperate } from "./c-interop.ts";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { buildLibrary, ROOT, run, rustc } from "./c-library.ts";

const args = process.argv.slice(2);
const release = args.includes("--release");
const sanitize = args.find((a) => a.startsWith("--sanitize="))?.split("=")[1];
const threads = sanitize === "thread";
const group = args.filter((a) => !a.startsWith("--"));

/** The library, instrumented too for `thread`. */
function build(): { library: string; needs: string[] } {
	const profile = release ? ["--release"] : [];
	if (!threads) return buildLibrary(profile);
	const { library, needs } = buildLibrary(
		[...profile, "-Zbuild-std", "--target", rustc("host-tuple")],
		{ RUSTC_BOOTSTRAP: "1", RUSTFLAGS: "-Zsanitizer=thread" },
	);
	return { library, needs: [...threadRuntime(), ...needs] };
}

/** Rust's ThreadSanitizer: the C compiler's own may lack what Rust calls. */
function threadRuntime(): string[] {
	const directory = rustc("target-libdir");
	const found = new Bun.Glob("librustc-*_rt.tsan.a").scanSync(directory);
	const [runtime] = [...found];
	if (!runtime) throw new Error("this toolchain has no ThreadSanitizer");
	const whole = ["-Wl,--whole-archive", join(directory, runtime)];
	return [...whole, "-Wl,--no-whole-archive", "-lstdc++", "-lrt", "-rdynamic"];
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

/** ThreadSanitizer cannot place its memory with much address randomisation. */
const fixed = threads ? ["setarch", "-R"] : [];
const { library, needs } = build();
const work = mkdtempSync(join(tmpdir(), "wt-c-api-"));
try {
	certificates(work);
	const compile = (name: string, sources: string[]) => {
		const program = join(work, name);
		const cc = [process.env.CC ?? "cc", "-std=c11", "-g", "-O1", "-pthread"];
		if (sanitize) cc.push(`-fsanitize=${sanitize}`);
		const strict = ["-Wall", "-Wextra", "-Werror", "-pedantic"];
		const objects = sources.map((source, at) => {
			const object = join(work, `${name}-${at}.o`);
			run([
				...cc,
				...strict,
				"-Icrates/ffi/include",
				"-c",
				source,
				"-o",
				object,
			]);
			return object;
		});
		// Linking with the flag would add the C compiler's own runtime.
		const link = threads ? cc.slice(0, -1) : cc;
		run([...link, "-o", program, ...objects, library, ...needs]);
		return program;
	};
	const suppressions = `suppressions=${ROOT}/crates/ffi/conformance/tsan.supp`;
	const options = { WT_CERTS: work, TSAN_OPTIONS: suppressions };
	if (args.includes("--interop")) {
		const harness = "crates/ffi/conformance/harness.c";
		const peer = compile("peer", [harness, "crates/ffi/interop/peer.c"]);
		await interoperate([...fixed, peer], work, options);
	} else {
		const scenarios = new Bun.Glob("crates/ffi/conformance/*.c").scanSync(ROOT);
		const conformance = compile("conformance", [...scenarios].sort());
		process.stdout.write(run([...fixed, conformance, ...group], options));
		if (group.length === 0) {
			const said = run(
				[...fixed, compile("echo", ["examples/c/echo.c"])],
				options,
			);
			if (said !== "hello\n") throw new Error(`the example said: ${said}`);
			console.log("ok example");
		}
	}
} finally {
	rmSync(work, { recursive: true, force: true });
}
