import { afterEach, describe, expect, it } from "bun:test";
import { spawnSync } from "node:child_process";
import {
	copyFileSync,
	mkdirSync,
	mkdtempSync,
	readdirSync,
	readFileSync,
	rmSync,
	writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";

const PROJECT_ROOT = join(import.meta.dir, "..", "..", "..", "..");
const CHILD_TIMEOUT = 20_000;
const tempRoots: string[] = [];

afterEach(() => {
	for (const root of tempRoots.splice(0))
		rmSync(root, { recursive: true, force: true });
});

function tempDir(prefix: string): string {
	const dir = mkdtempSync(join(tmpdir(), prefix));
	tempRoots.push(dir);
	return dir;
}

// Everything the gate reads: manifests, first-party Rust, clippy and cargo
// config, the production build scripts, workflows and the policy snapshot.
const GATE_INPUT =
	/(^|\/)Cargo\.toml$|^(crates|tools)\/.*\.rs$|(^|\/)\.?clippy\.toml$|^package\.json$|^crates\/wasm\/build-wasm\.sh$|^scripts\/build-native\.ts$|^\.github\/workflows\/.*\.ya?ml$|^docs\/rust-lints\/policy\.json$/;

// Walks the checkout rather than asking git, so the copy also works in the
// git-archive trees the mutation harness tests.
const SKIP_DIRS = new Set([
	"node_modules",
	"target",
	"vendor",
	"pkg",
	"corpora",
]);
function gateInputs(dir: string, out: string[]): void {
	for (const entry of readdirSync(join(PROJECT_ROOT, dir), {
		withFileTypes: true,
	})) {
		const rel = dir ? `${dir}/${entry.name}` : entry.name;
		if (entry.isDirectory()) {
			const hidden = entry.name.startsWith(".") && rel !== ".github";
			if (
				!hidden &&
				!SKIP_DIRS.has(entry.name) &&
				!entry.name.startsWith("target-")
			)
				gateInputs(rel, out);
		} else if (entry.isFile() && GATE_INPUT.test(rel)) out.push(rel);
	}
}

function copyRepo(): string {
	const root = tempDir("wt-rust-lints-");
	const inputs: string[] = [];
	gateInputs("", inputs);
	for (const rel of inputs) {
		const dest = join(root, rel);
		mkdirSync(dirname(dest), { recursive: true });
		copyFileSync(join(PROJECT_ROOT, rel), dest);
	}
	expect(inputs.length, "fixture copy size").toBeGreaterThan(400);
	return root;
}

function edit(root: string, rel: string, from: string, to: string): void {
	const path = join(root, rel);
	const text = readFileSync(path, "utf8");
	expect(text.split(from).length - 1, `${rel} anchor ${from}`).toBe(1);
	writeFileSync(path, text.replace(from, to));
}

function append(root: string, rel: string, text: string): void {
	writeFileSync(join(root, rel), readFileSync(join(root, rel), "utf8") + text);
}

function runGate(root?: string, ...args: string[]) {
	const env = { ...process.env };
	delete env.CHECK_RUST_LINTS_ROOT;
	delete env.CHECK_RUST_LINTS_ROOT_UNSAFE_TEST_SEAM;
	if (root) {
		env.CHECK_RUST_LINTS_ROOT = root;
		env.CHECK_RUST_LINTS_ROOT_UNSAFE_TEST_SEAM = "1";
	}
	const result = spawnSync(
		process.execPath,
		["scripts/check-rust-lints.ts", ...args],
		{ cwd: PROJECT_ROOT, env, encoding: "utf8", timeout: CHILD_TIMEOUT },
	);
	if (result.error) throw result.error;
	if (result.status === null)
		throw new Error(`rust lint gate stopped (${result.signal})`);
	return result;
}

function expectRejected(root: string, message: string): void {
	const res = runGate(root);
	expect(res.stderr, "violation diagnostic").toContain(message);
	expect(res.status, "gate exit status").toBe(1);
}

const NATIVE_LIB = "crates/native/src/lib.rs";

describe("rust lint policy gate", () => {
	it("passes on the real repository", () => {
		const res = runGate();
		expect(res.stderr, "clean diagnostics").toBe("");
		expect(res.status, res.stderr).toBe(0);
		expect(res.stdout).toContain("1 reviewed #[ignore]");
	}, 25_000);

	it("passes on an unmodified copy of its inputs", () => {
		const res = runGate(copyRepo());
		expect(res.stderr, "clean diagnostics").toBe("");
		expect(res.status, res.stderr).toBe(0);
	}, 25_000);

	it("rejects a weakened shared lint table", () => {
		const root = copyRepo();
		edit(root, "Cargo.toml", 'unwrap_used = "deny"', 'unwrap_used = "warn"');
		expectRejected(
			root,
			'Cargo.toml: [workspace.lints.clippy] unwrap_used is "warn"; the shared table only denies or forbids',
		);
		expectRejected(
			root,
			"Cargo.toml: lint table differs from the reviewed snapshot",
		);
	}, 25_000);

	it("keeps the guide floor even when the snapshot is regenerated", () => {
		const root = copyRepo();
		edit(root, "Cargo.toml", 'expect_used = "deny"\n', "");
		expect(runGate(root, "--update").status, "snapshot update").toBe(0);
		expectRejected(
			root,
			"Cargo.toml: [workspace.lints.clippy] must set expect_used; it is part of the guide's floor",
		);
	}, 25_000);

	it("keeps every adopted lint in the floor after a snapshot update", () => {
		// The lints the reviewed table adopts today. Each must stay even when
		// the manifest and its snapshot both drop it.
		const adopted = JSON.parse(
			readFileSync(join(PROJECT_ROOT, "docs/rust-lints/policy.json"), "utf8"),
		).manifests["Cargo.toml"]["workspace.lints"] as Record<
			string,
			Record<string, unknown>
		>;
		const root = copyRepo();
		const path = join(root, "Cargo.toml");
		let toml = readFileSync(path, "utf8");
		const names: [string, string][] = Object.entries(adopted).flatMap(
			([tool, lints]) =>
				Object.keys(lints).map((n): [string, string] => [tool, n]),
		);
		expect(names.length, "adopted lints").toBeGreaterThanOrEqual(27);
		for (const [, name] of names) {
			const line = new RegExp(`^${name} = .*\\n`, "m");
			expect(line.test(toml), `Cargo.toml sets ${name}`).toBe(true);
			toml = toml.replace(line, "");
		}
		writeFileSync(path, toml);
		expect(runGate(root, "--update").status, "snapshot update").toBe(0);
		const res = runGate(root);
		for (const [tool, name] of names)
			expect(res.stderr).toContain(
				`Cargo.toml: [workspace.lints.${tool}] must set ${name}; it is part of the guide's floor`,
			);
		expect(res.status, "gate exit status").toBe(1);
	}, 25_000);

	it("honors a floor parity exception only when the gate lists it", () => {
		const root = copyRepo();
		edit(root, "crates/wasm/Cargo.toml", 'panic = "deny"\n', "");
		edit(
			root,
			"docs/rust-lints/policy.json",
			'"crates/wasm/Cargo.toml": {\n\t\t\t"rust.unreachable_pub"',
			'"crates/wasm/Cargo.toml": {\n\t\t\t"clippy.panic": "not reviewed in the gate",\n\t\t\t"rust.unreachable_pub"',
		);
		expectRejected(
			root,
			"docs/rust-lints/policy.json: parityExceptions lets crates/wasm/Cargo.toml drop clippy.panic, a floor lint",
		);
		expectRejected(
			root,
			'crates/wasm/Cargo.toml: [lints.clippy] panic is missing; parity with [workspace.lints] needs "deny" or stronger',
		);
	}, 25_000);

	it("rejects a standalone crate table below parity", () => {
		const root = copyRepo();
		edit(root, "crates/wasm/Cargo.toml", 'panic = "deny"\n', "");
		expectRejected(
			root,
			'crates/wasm/Cargo.toml: [lints.clippy] panic is missing; parity with [workspace.lints] needs "deny" or stronger',
		);
	}, 25_000);

	it("rejects a workspace member that opts out of the shared table", () => {
		const root = copyRepo();
		edit(root, "crates/native/Cargo.toml", "[lints]\nworkspace = true\n", "");
		expectRejected(
			root,
			"crates/native/Cargo.toml: must opt into the shared lint table with exactly `[lints] workspace = true`",
		);
	}, 25_000);

	it("rejects a nested clippy.toml", () => {
		const root = copyRepo();
		writeFileSync(join(root, "crates/native/clippy.toml"), "msrv = '1.80'\n");
		expectRejected(
			root,
			"crates/native/clippy.toml: only the root clippy.toml may configure clippy",
		);
	}, 25_000);

	it("rejects #[allow] and #[warn], including through cfg_attr", () => {
		const root = copyRepo();
		append(root, NATIVE_LIB, "\n#[allow(clippy::unwrap_used)]\nfn a() {}\n");
		expectRejected(
			root,
			'#[allow(clippy::unwrap_used)] lowers a lint level; fix the code or use #[expect(lint, reason = "...")]',
		);
		const nested = copyRepo();
		append(
			nested,
			NATIVE_LIB,
			"\n#[cfg_attr(test, warn(dead_code))]\nfn b() {}\n",
		);
		expectRejected(nested, "#[warn(dead_code)] lowers a lint level");
	}, 25_000);

	it("ignores attribute text in comments and string literals", () => {
		const root = copyRepo();
		append(
			root,
			NATIVE_LIB,
			'\n// #[allow(dead_code)]\n/* #[ignore] */\nconst _S: &str = "#[allow(x)]";\nconst _R: &str = r#"#[expect(x)]"#;\n',
		);
		const res = runGate(root);
		expect(res.stderr, "no diagnostics").toBe("");
		expect(res.status).toBe(0);
	}, 25_000);

	it("rejects #[expect] without a reason", () => {
		const root = copyRepo();
		append(root, NATIVE_LIB, "\n#[expect(\n    dead_code\n)]\nfn c() {}\n");
		expectRejected(
			root,
			'#[expect(dead_code)] needs at least one lint and a non-empty reason = "..."',
		);
		const empty = copyRepo();
		append(
			empty,
			NATIVE_LIB,
			'\n#[expect(dead_code, reason = " ")]\nfn d() {}\n',
		);
		expectRejected(empty, "needs at least one lint and a non-empty reason");
	}, 25_000);

	it("rejects an #[ignore] outside the reviewed allowlist", () => {
		const root = copyRepo();
		append(
			root,
			NATIVE_LIB,
			'\n#[cfg(test)]\nmod slow {\n    #[test]\n    #[ignore = "slow"]\n    fn new_slow() {}\n}\n',
		);
		expectRejected(
			root,
			"#[ignore] on new_slow is not in the reviewed ignoredTests allowlist",
		);
	}, 25_000);

	describe("addon promises settle through promise_napi", () => {
		const ASYNC_FN =
			"#[napi] async fn settles through napi-rs's unguarded threadsafe function";
		const lines = (root: string) =>
			readFileSync(join(root, NATIVE_LIB), "utf8").split("\n").length;

		it("rejects a napi async fn, past docs and other attributes", () => {
			const root = copyRepo();
			const at = lines(root) + 1;
			append(
				root,
				NATIVE_LIB,
				'\n#[napi(ts_args_type = "chunk: [Buffer]")]\n/// Reads.\n#[expect(clippy::unused_async, reason = "x")]\npub(crate) async fn read() {}\n',
			);
			expectRejected(root, `${NATIVE_LIB}:${at}: ${ASYNC_FN}`);
			const bare = copyRepo();
			append(bare, NATIVE_LIB, "\n#[napi_derive::napi]\nasync fn wait() {}\n");
			expectRejected(bare, ASYNC_FN);
		}, 25_000);

		it("rejects a napi async fn behind cfg_attr or with qualifiers after async", () => {
			const root = copyRepo();
			const at = lines(root) + 1;
			append(
				root,
				NATIVE_LIB,
				'\n#[cfg_attr(not(test), napi)]\npub async fn wait() {}\n#[napi]\npub async unsafe fn read() {}\n#[cfg_attr(all(), inline, napi(js_name = "w"))]\npub async unsafe extern "C" fn write() {}\n',
			);
			expectRejected(root, `${NATIVE_LIB}:${at}: ${ASYNC_FN}`);
			expectRejected(root, `${NATIVE_LIB}:${at + 2}: ${ASYNC_FN}`);
			expectRejected(root, `${NATIVE_LIB}:${at + 4}: ${ASYNC_FN}`);
		}, 25_000);

		it("rejects Env::spawn_future and execute_tokio_future", () => {
			const root = copyRepo();
			const at = lines(root) + 1;
			append(
				root,
				NATIVE_LIB,
				"\nfn a(env: napi::Env) { let _ = env.spawn_future(async { Ok(()) }); }\nfn b() { napi::bindgen_prelude::execute_tokio_future(); }\n",
			);
			expectRejected(
				root,
				`${NATIVE_LIB}:${at}: spawn_future settles through napi-rs's unguarded threadsafe function; use env.spawn_settled`,
			);
			expectRejected(
				root,
				`${NATIVE_LIB}:${at + 1}: execute_tokio_future settles through`,
			);
		}, 25_000);

		it("rejects Env::create_deferred, JsDeferred and AsyncTask", () => {
			const root = copyRepo();
			const at = lines(root) + 1;
			append(
				root,
				NATIVE_LIB,
				"\nfn a(env: napi::Env) { let _ = env.create_deferred(|_| Ok(())); }\nfn b(_: napi::JsDeferred<(), fn(napi::Env) -> napi::Result<()>>) {}\nfn c() -> napi::bindgen_prelude::AsyncTask<T> { todo!() }\n",
			);
			expectRejected(
				root,
				`${NATIVE_LIB}:${at}: create_deferred settles through napi-rs's unguarded threadsafe function`,
			);
			expectRejected(
				root,
				`${NATIVE_LIB}:${at + 1}: JsDeferred settles through napi-rs's unguarded threadsafe function`,
			);
			expectRejected(
				root,
				`${NATIVE_LIB}:${at + 2}: AsyncTask settles through napi async work, outside promise_napi`,
			);
		}, 25_000);

		it("accepts a plain async fn, a napi fn returning a promise, and mentions outside code", () => {
			const root = copyRepo();
			append(
				root,
				NATIVE_LIB,
				'\npub async fn helper() {}\n#[napi]\npub fn read(env: napi::Env) -> napi::Result<napi::JsObject> { todo!() }\n// env.spawn_future and #[napi] async fn\nconst _S: &str = "#[napi] async fn execute_tokio_future";\n#[napi]\nimpl X {}\n#[cfg_attr(test, inline)]\npub async fn plain() {}\n// env.create_deferred() returns a JsDeferred; AsyncTask\n',
			);
			const res = runGate(root);
			expect(res.stderr, "no diagnostics").toBe("");
			expect(res.status).toBe(0);
			expect(res.stdout).toContain("#[napi] items with no async fn");
		}, 25_000);
	});

	it("rejects losing a pinned #![forbid(unsafe_code)]", () => {
		const root = copyRepo();
		edit(root, "crates/adversary/src/main.rs", "#![forbid(unsafe_code)]\n", "");
		expectRejected(
			root,
			"crates/adversary/src/main.rs: lost #![forbid(unsafe_code)]",
		);
	}, 25_000);

	describe("insecure test feature leakage", () => {
		it("rejects dev-insecure in the wasm default features", () => {
			const root = copyRepo();
			edit(
				root,
				"crates/wasm/Cargo.toml",
				"default = []",
				'default = ["dev-insecure"]',
			);
			expectRejected(
				root,
				"crates/wasm/Cargo.toml: feature default enables the test-only feature dev-insecure by default",
			);
		}, 25_000);

		it("rejects dev-insecure in the production wasm build", () => {
			const root = copyRepo();
			edit(
				root,
				"crates/wasm/build-wasm.sh",
				"build --release --target wasm32-unknown-unknown\n",
				"build --release --target wasm32-unknown-unknown --features dev-insecure\n",
			);
			expectRejected(
				root,
				"enables a test-only feature outside the pkg (test) build; dist and web builds must not",
			);
		}, 25_000);

		it("rejects losing the shipped-build compile_error guard", () => {
			const root = copyRepo();
			edit(
				root,
				"crates/wasm/src/lib.rs",
				'#[cfg(all(feature = "dev-insecure", wt_ship_production))]',
				'#[cfg(all(feature = "dev-insecure", wt_ship_production, any()))]',
			);
			expectRejected(
				root,
				'crates/wasm/src/lib.rs: lost the #[cfg(all(feature = "dev-insecure", wt_ship_production))] compile_error! guard',
			);
		}, 25_000);

		it("rejects features passed to the addon release build", () => {
			const root = copyRepo();
			edit(
				root,
				"scripts/build-native.ts",
				'"--platform",',
				'"--platform",\n\t\t"--features",\n\t\t"dev-insecure",',
			);
			expectRejected(
				root,
				"scripts/build-native.ts: the addon release build must not pass cargo features",
			);
		}, 25_000);

		it("rejects a test-only feature in a package script that builds the addon", () => {
			const root = copyRepo();
			edit(
				root,
				"package.json",
				'"build:native": "bun scripts/build-native.ts",',
				'"build:native": "bun scripts/build-native.ts --features dev-insecure",',
			);
			expectRejected(
				root,
				"package.json: script build:native passes a cargo feature to a production build",
			);
			const renamed = copyRepo();
			edit(
				renamed,
				"package.json",
				'"build:native": "bun scripts/build-native.ts",',
				'"build:native": "bun scripts/build-native.ts",\n\t\t"native:dev": "bun scripts/build-native.ts -F dev-insecure",',
			);
			expectRejected(
				renamed,
				"package.json: script native:dev passes a cargo feature to a production build",
			);
			// Named as a production build, though the command matches no build tool.
			const named = copyRepo();
			edit(
				named,
				"package.json",
				'"build:wasm:dist": "crates/wasm/build-wasm.sh dist",',
				'"build:wasm:dist": "wasm-pack build crates/wasm -- --features dev-insecure",',
			);
			expectRejected(
				named,
				"package.json: script build:wasm:dist passes a cargo feature to a production build",
			);
		}, 60_000);

		it("rejects an unreviewed test-only feature name", () => {
			const root = copyRepo();
			edit(
				root,
				"crates/native/Cargo.toml",
				"default = []",
				"default = []\ntest-hooks = []",
			);
			expectRejected(
				root,
				"crates/native/Cargo.toml: feature test-hooks looks test-only",
			);
		}, 25_000);
	});
});

function writeFile(root: string, rel: string, text: string): void {
	mkdirSync(dirname(join(root, rel)), { recursive: true });
	writeFileSync(join(root, rel), text);
}

const LOWERED = "lowers a lint level through rustc flags";
const WORKFLOW = ".github/workflows/weaken.yml";
function workflow(env: string, run: string): string {
	return `name: weaken\non: push\n${env}jobs:\n  lint:\n    runs-on: ubuntu-24.04\n    steps:\n      - run: ${run}\n`;
}

describe("lint levels lowered outside the lint tables", () => {
	it("rejects a hidden .clippy.toml at any depth", () => {
		// The reviewer's bypass: this silenced large_futures and passed the gate.
		const root = copyRepo();
		writeFile(
			root,
			"crates/native/.clippy.toml",
			"future-size-threshold = 100000000\n",
		);
		expectRejected(
			root,
			"crates/native/.clippy.toml: only the root clippy.toml may configure clippy",
		);
		const outside = copyRepo();
		writeFile(outside, "crates/.clippy.toml", "msrv = '1.80'\n");
		expectRejected(
			outside,
			"crates/.clippy.toml: only the root clippy.toml may configure clippy",
		);
	}, 25_000);

	it("rejects lint-lowering rustflags in a cargo config, glued or spaced", () => {
		for (const flags of [
			'["-Aclippy::unwrap_used"]',
			'["--cap-lints", "warn"]',
			'"-W clippy::panic"',
		]) {
			const root = copyRepo();
			writeFile(
				root,
				"crates/native/.cargo/config.toml",
				`[build]\nrustflags = ${flags}\n`,
			);
			expectRejected(root, `crates/native/.cargo/config.toml: ${LOWERED}`);
		}
	}, 60_000);

	it("rejects RUSTFLAGS that lower a lint in a workflow env", () => {
		const root = copyRepo();
		writeFile(
			root,
			WORKFLOW,
			workflow(
				'env:\n  RUSTFLAGS: "-A clippy::unwrap_used"\n',
				"cargo clippy --workspace -- -D warnings",
			),
		);
		expectRejected(root, `${WORKFLOW} (RUSTFLAGS): ${LOWERED}`);
	}, 25_000);

	it("rejects lint-lowering flags in a workflow run script", () => {
		for (const run of [
			`echo "RUSTFLAGS=--cap-lints=allow" >> "$GITHUB_ENV"`,
			"cargo clippy --workspace -- -D warnings -A clippy::panic",
		]) {
			const root = copyRepo();
			writeFile(root, WORKFLOW, workflow("", `'${run}'`));
			expectRejected(root, `${WORKFLOW}:1: ${LOWERED}`);
		}
	}, 40_000);

	it("rejects CLIPPY_CONF_DIR in a workflow", () => {
		const root = copyRepo();
		writeFile(
			root,
			WORKFLOW,
			workflow(
				"env:\n  CLIPPY_CONF_DIR: crates/native\n",
				"cargo clippy --workspace -- -D warnings",
			),
		);
		expectRejected(
			root,
			`${WORKFLOW} (CLIPPY_CONF_DIR): sets CLIPPY_CONF_DIR, which replaces the reviewed root clippy.toml`,
		);
	}, 25_000);

	it("accepts linker flags and ordinary clippy runs in a workflow", () => {
		const root = copyRepo();
		writeFile(
			root,
			WORKFLOW,
			workflow(
				'env:\n  RUSTFLAGS: "-C link-arg=-Wl,--as-needed"\n',
				"cargo clippy --workspace --all-targets -- -D warnings",
			),
		);
		const res = runGate(root);
		expect(res.stderr, "no diagnostics").toBe("");
		expect(res.status).toBe(0);
	}, 25_000);

	it("rejects lint-lowering flags in a package script", () => {
		const root = copyRepo();
		const path = join(root, "package.json");
		const pkg = JSON.parse(readFileSync(path, "utf8"));
		pkg.scripts["lint:loose"] = "RUSTFLAGS=-Awarnings cargo clippy";
		writeFileSync(path, JSON.stringify(pkg, null, "\t"));
		expectRejected(root, `package.json (script lint:loose): ${LOWERED}`);
	}, 25_000);

	it("rejects lint-lowering flags in a shell script", () => {
		const root = copyRepo();
		writeFile(
			root,
			"scripts/loose.sh",
			"#!/bin/bash\ncargo clippy -- --force-warn clippy::unwrap_used\n",
		);
		expectRejected(root, `scripts/loose.sh:2: ${LOWERED}`);
	}, 25_000);

	it("rejects an inner #![cfg_attr(.., allow(..))]", () => {
		const root = copyRepo();
		const path = join(root, NATIVE_LIB);
		writeFileSync(
			path,
			`#![cfg_attr(not(test), allow(dead_code))]\n${readFileSync(path, "utf8")}`,
		);
		expectRejected(
			root,
			`${NATIVE_LIB}:1: #[allow(dead_code)] lowers a lint level`,
		);
	}, 25_000);

	it("rejects a member [lints] override beside workspace = true", () => {
		const root = copyRepo();
		edit(
			root,
			"crates/native/Cargo.toml",
			"[lints]\nworkspace = true\n",
			'[lints]\nworkspace = true\nclippy = { unwrap_used = "allow" }\n',
		);
		expectRejected(
			root,
			"crates/native/Cargo.toml: must opt into the shared lint table with exactly `[lints] workspace = true`",
		);
		expectRejected(
			root,
			"crates/native/Cargo.toml: lint table differs from the reviewed snapshot",
		);
	}, 25_000);
});

const TEST_YML = ".github/workflows/test.yml";
const ciJob = (job: string) => `${TEST_YML} jobs.${job}:`;
const CI_STEPS = [
	{ job: "test", run: "bun scripts/check-rust-lints.ts" },
	{
		job: "test",
		run: "cargo clippy --locked --workspace --all-targets -- -D warnings",
	},
	{
		job: "windows-rust-checks",
		run: "cargo clippy --workspace --locked --all-targets -- -D clippy::all -D warnings",
	},
];

describe("CI lint steps in the test workflow", () => {
	it("rejects a test job without each lint step", () => {
		for (const { job, run } of CI_STEPS) {
			const root = copyRepo();
			edit(root, TEST_YML, `run: ${run}\n`, "run: echo skipped\n");
			expectRejected(
				root,
				`${ciJob(job)} must run \`${run}\` in exactly one step; it is a CI lint gate`,
			);
		}
	}, 60_000);

	it("rejects a lint step under another condition", () => {
		const root = copyRepo();
		edit(
			root,
			TEST_YML,
			"if: runner.os == 'Linux'\n        run: cargo clippy --locked",
			"if: runner.os == 'Windows'\n        run: cargo clippy --locked",
		);
		expectRejected(
			root,
			`${ciJob("test")} the \`${CI_STEPS[1]?.run}\` step must run only if runner.os == 'Linux' and fail the job`,
		);
		const gated = copyRepo();
		edit(
			gated,
			TEST_YML,
			`run: ${CI_STEPS[0]?.run}\n`,
			`if: runner.os == 'Windows'\n        run: ${CI_STEPS[0]?.run}\n`,
		);
		expectRejected(
			gated,
			`${ciJob("test")} the \`${CI_STEPS[0]?.run}\` step must run unconditionally and fail the job`,
		);
	}, 40_000);

	it("rejects a test job that cannot fail the run", () => {
		for (const job of ["test", "windows-rust-checks"]) {
			const root = copyRepo();
			edit(
				root,
				TEST_YML,
				`\n  ${job}:\n`,
				`\n  ${job}:\n    continue-on-error: true\n`,
			);
			expectRejected(
				root,
				`${ciJob(job)} must exist and run unconditionally; it runs the Rust lint gate and clippy`,
			);
		}
	}, 40_000);

	it("rejects a lint step that cannot fail the job", () => {
		for (const { job, run } of CI_STEPS) {
			const root = copyRepo();
			edit(
				root,
				TEST_YML,
				`run: ${run}\n`,
				`continue-on-error: true\n        run: ${run}\n`,
			);
			expectRejected(root, `${ciJob(job)} the \`${run}\` step must run`);
		}
	}, 60_000);
});

// The gate keeps the table; this proves the table itself rejects real code.
// A standalone fixture crate gets the reviewed shared table and clippy.toml,
// so no tree file is edited and no dependency is fetched.
function tomlEntry(value: unknown): string {
	if (typeof value === "string") return JSON.stringify(value);
	const fields = Object.entries(value as Record<string, unknown>).map(
		([name, field]) => `${name} = ${JSON.stringify(field)}`,
	);
	return `{ ${fields.join(", ")} }`;
}

function fixtureCrate(lib: string): string {
	const root = tempDir("wt-rust-lints-crate-");
	const policy = JSON.parse(
		readFileSync(join(PROJECT_ROOT, "docs/rust-lints/policy.json"), "utf8"),
	) as {
		manifests: Record<
			string,
			Record<string, Record<string, Record<string, unknown>>>
		>;
	};
	const shared = policy.manifests["Cargo.toml"]?.["workspace.lints"] ?? {};
	const tables = Object.entries(shared).map(
		([tool, lints]) =>
			`[lints.${tool}]\n${Object.entries(lints)
				.map(([name, v]) => `${name} = ${tomlEntry(v)}`)
				.join("\n")}`,
	);
	expect(tables.length, "shared lint tools").toBe(2);
	writeFileSync(
		join(root, "Cargo.toml"),
		`[package]\nname = "lint_fixture"\nversion = "0.0.0"\nedition = "2024"\npublish = false\n\n[workspace]\n\n${tables.join("\n\n")}\n`,
	);
	copyFileSync(join(PROJECT_ROOT, "clippy.toml"), join(root, "clippy.toml"));
	mkdirSync(join(root, "src"));
	writeFileSync(join(root, "src/lib.rs"), lib);
	return root;
}

function clippy(root: string) {
	const toolchain = /channel\s*=\s*"([^"]+)"/.exec(
		readFileSync(join(PROJECT_ROOT, "rust-toolchain.toml"), "utf8"),
	)?.[1];
	const result = spawnSync(
		"cargo",
		["clippy", "--offline", "--all-targets", "--", "-D", "warnings"],
		{
			cwd: root,
			encoding: "utf8",
			timeout: 100_000,
			env: {
				...process.env,
				RUSTUP_TOOLCHAIN: process.env.RUSTUP_TOOLCHAIN ?? toolchain,
				CARGO_TARGET_DIR: join(root, "target"),
			},
		},
	);
	if (result.error) throw result.error;
	if (result.status === null)
		throw new Error(`cargo clippy stopped (${result.signal})`);
	return result;
}

const TEST_MODULE =
	"\n#[cfg(test)]\nmod tests {\n    #[test]\n    fn first_of_one() {\n        assert_eq!(super::first(&[1]).unwrap(), 1);\n    }\n}\n";

describe("the reviewed lint table under clippy -D warnings", () => {
	it("rejects an unwrap in production code and accepts one in a test", () => {
		const clean = clippy(
			fixtureCrate(
				`pub fn first(v: &[u8]) -> Option<u8> {\n    v.first().copied()\n}\n${TEST_MODULE}`,
			),
		);
		expect(clean.status, clean.stderr).toBe(0);
		const dirty = clippy(
			fixtureCrate(
				`pub fn first(v: &[u8]) -> Option<u8> {\n    Some(*v.first().unwrap())\n}\n${TEST_MODULE}`,
			),
		);
		expect(dirty.stderr, "clippy diagnostic").toContain(
			"used `unwrap()` on an `Option` value",
		);
		expect(dirty.stderr).toContain("-D clippy::unwrap-used");
		expect(dirty.status, "clippy exit status").toBe(101);
	}, 220_000);
});

describe("strict Rust lint entry points", () => {
	it("pins strict pre-commit clippy", () => {
		expect(
			readFileSync(join(PROJECT_ROOT, ".githooks/pre-commit"), "utf8").split(
				"\n",
			),
		).toContain(
			'  "${cargo_cmd[@]}" clippy --workspace --locked --all-targets -- -D clippy::all -D warnings',
		);
	});
	it("rejects workspace wrappers in cargo and workflow configuration", () => {
		const root = copyRepo();
		writeFile(
			root,
			".cargo/config.toml",
			'[build]\nrustc-workspace-wrapper = "local"\n',
		);
		writeFile(
			root,
			WORKFLOW,
			workflow("env:\n  RUSTC_WORKSPACE_WRAPPER: local\n", "cargo test"),
		);
		const res = runGate(root);
		expect(res.status).toBe(1);
		for (const file of [WORKFLOW, ".cargo/config.toml"])
			expect(res.stderr).toContain(file + ": sets a workspace rustc wrapper");
	});
	it("checks encoded flags in composite actions outside .github", () => {
		const root = copyRepo();
		const path = "tools/actions/lint/action.yaml";
		const action = (flag: string) =>
			writeFile(
				root,
				path,
				`runs:\n  using: composite\n  steps:\n    - shell: bash\n      env:\n        CARGO_ENCODED_RUSTFLAGS: "-Copt-level=1\\x1f${flag}"\n      run: cargo test\n`,
			);
		action("-Dwarnings");
		expect(runGate(root).status).toBe(0);
		action("-Awarnings");
		expectRejected(
			root,
			path + " (CARGO_ENCODED_RUSTFLAGS): lowers a lint level",
		);
	});
	it("rejects a shell-escaped encoded lint override", () => {
		const root = copyRepo();
		writeFile(
			root,
			"scripts/encoded.sh",
			"export CARGO_ENCODED_RUSTFLAGS=$'-Copt-level=1\\x1f-Awarnings'\n",
		);
		expectRejected(root, "scripts/encoded.sh:1: lowers a lint level");
	});
	it("pins exactly two bench-only spawn_future owners", () => {
		const root = copyRepo();
		const file = "tools/bench/mirror-send/fanout/src/lib.rs";
		edit(root, file, "fn mirror_group_async(", "fn moved(");
		const res = runGate(root);
		expect(res.status).toBe(1);
		expect(res.stderr).toContain(
			"missing reviewed bench-only spawn_future in mirror_group_async",
		);
		expect(res.stderr).toContain("spawn_future settles through");
	});
	it("rejects extra bench-only spawn_future calls", () => {
		const root = copyRepo();
		writeFile(
			root,
			"tools/bench/extra/src/lib.rs",
			"fn other(){env.spawn_future(async move {});}",
		);
		expectRejected(
			root,
			"tools/bench/extra/src/lib.rs:1: spawn_future settles through",
		);
	});
});
