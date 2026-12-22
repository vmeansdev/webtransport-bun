import { afterEach, describe, expect, it } from "bun:test";
import { spawnSync } from "node:child_process";
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";

const PROJECT_ROOT = join(import.meta.dir, "..", "..", "..", "..");
const tempRoots: string[] = [];

afterEach(() => {
	for (const root of tempRoots.splice(0)) {
		rmSync(root, { recursive: true, force: true });
	}
});

// Each test allows 25 seconds per sequential child, including setup and cleanup.
const CHILD_TIMEOUT = 20_000;

function runStructure(files?: Record<string, string>) {
	const env = { ...process.env };
	delete env.CHECK_STRUCTURE_ROOT;
	delete env.CHECK_STRUCTURE_ROOT_UNSAFE_TEST_SEAM;
	if (files) {
		const root = mkdtempSync(join(tmpdir(), "wt-structure-"));
		tempRoots.push(root);
		for (const [relPath, content] of Object.entries(files)) {
			const full = join(root, relPath);
			mkdirSync(dirname(full), { recursive: true });
			writeFileSync(full, content);
		}
		env.CHECK_STRUCTURE_ROOT = root;
		env.CHECK_STRUCTURE_ROOT_UNSAFE_TEST_SEAM = "1";
	}
	const result = spawnSync(process.execPath, ["scripts/check-structure.ts"], {
		cwd: PROJECT_ROOT,
		env,
		encoding: "utf8",
		timeout: CHILD_TIMEOUT,
	});
	if (result.error) throw result.error;
	if (result.status === null) {
		throw new Error(
			`structure checker stopped (${result.signal}): ${result.stderr}`,
		);
	}
	return result;
}

function expectCycleMembers(stderr: string) {
	const members = stderr
		.split("runtime import cycle: ")[1]
		?.split(". Break")[0]
		?.split(", ")
		.sort();
	expect(members, "cycle participants").toEqual([
		"packages/webtransport/src/a.ts",
		"packages/webtransport/src/b.ts",
	]);
}
describe("structural and modularity policy", () => {
	it("passes on the real repository", () => {
		const res = runStructure();
		expect(res.stderr, "clean structural diagnostics").toBe("");
		expect(res.status, res.stderr).toBe(0);
		expect(res.stdout).toContain("structural check passed");
	}, 25_000);

	it("rejects new production files above the 300-line ceiling", () => {
		const tooLong = Array.from(
			{ length: 305 },
			(_, i) => `export const v${i} = ${i};`,
		).join("\n");
		const res = runStructure({
			"packages/webtransport/src/too-big.ts": tooLong,
		});
		expect(res.status).toBe(1);
		expect(res.stderr, "new source diagnostic").toContain(
			"packages/webtransport/src/too-big.ts: has 305 lines (max 300)",
		);
	}, 25_000);

	it("counts the last source line once with or without a trailing newline", () => {
		const lines = (n: number) =>
			Array.from({ length: n }, (_, i) => `export const v${i} = ${i};\n`).join(
				"",
			);
		const atCap = runStructure({
			"packages/webtransport/src/at-cap.ts": lines(300),
		});
		expect(atCap.status, atCap.stderr).toBe(0);
		const overCap = runStructure({
			"packages/webtransport/src/over-cap.ts": lines(301),
		});
		expect(overCap.status).toBe(1);
		expect(overCap.stderr).toContain("has 301 lines (max 300)");
		const unterminated = runStructure({
			"packages/webtransport/src/unterminated.ts": lines(301).trimEnd(),
		});
		expect(unterminated.status).toBe(1);
		expect(unterminated.stderr).toContain("has 301 lines (max 300)");
	}, 75_000);

	it("enforces the 300-line ceiling uniformly with no ratchet exceptions", () => {
		const grown = Array.from({ length: 305 }, () => "// line").join("\n");
		const res = runStructure({
			"packages/webtransport/src/backend.ts": grown,
		});
		expect(res.status).toBe(1);
		expect(res.stderr, "legacy source diagnostic").toContain(
			"packages/webtransport/src/backend.ts: has 305 lines (max 300)",
		);
	}, 25_000);

	it("exempts files under a *_tests/ directory that has a sibling coordinator", () => {
		const big = Array.from({ length: 400 }, () => "// test line").join("\n");
		const res = runStructure({
			"crates/wasm/src/foo_tests.rs": "mod topic;\n",
			"crates/wasm/src/foo_tests/topic.rs": big,
		});
		expect(res.status, res.stderr).toBe(0);
	}, 25_000);

	it("does not exempt a *_tests/ directory without a sibling coordinator", () => {
		const big = Array.from({ length: 400 }, () => "// test line").join("\n");
		const res = runStructure({ "crates/wasm/src/foo_tests/topic.rs": big });
		expect(res.status).toBe(1);
		expect(res.stderr, "orphan module diagnostic").toContain(
			"crates/wasm/src/foo_tests/topic.rs: has 400 lines (max 300)",
		);
	}, 25_000);

	it("does not exempt a directory whose name does not end in _tests", () => {
		const big = Array.from({ length: 400 }, () => "// test line").join("\n");
		const res = runStructure({
			"crates/wasm/src/foo_testsuite.rs": "mod topic;\n",
			"crates/wasm/src/foo_testsuite/topic.rs": big,
		});
		expect(res.status).toBe(1);
		expect(res.stderr, "near suffix diagnostic").toContain(
			"crates/wasm/src/foo_testsuite/topic.rs: has 400 lines (max 300)",
		);
	}, 25_000);

	it("exempts *_tests.rs test-only Rust files from the production line cap", () => {
		const bigTests = Array.from({ length: 2000 }, () => "// test line").join(
			"\n",
		);
		const res = runStructure({
			"crates/wasm/src/foo_tests.rs": bigTests,
		});
		expect(res.status, res.stderr).toBe(0);
	}, 25_000);

	it("blocks WASM TypeScript modules from importing native-only modules", () => {
		for (const [file, specifier] of [
			[
				"packages/webtransport/src/wasm/client/helper.ts",
				"../../native/native-loader.js",
			],
			["packages/webtransport/src/wasm.ts", "./index.js"],
			["packages/webtransport/src/sink/wasm-sink.ts", "../native/addon.js"],
		]) {
			const res = runStructure({
				[file as string]: `import { x } from "${specifier}";\nexport const y = x;\n`,
			});
			expect(res.status, file).toBe(1);
			expect(res.stderr).toContain("WASM module imports native-only module");
		}
	}, 75_000);

	it("blocks native TypeScript modules from importing WASM-only modules", () => {
		for (const [file, specifier] of [
			[
				"packages/webtransport/src/native/streams/streams.ts",
				"../../wasm/facade/wasm-webtransport.js",
			],
			["packages/webtransport/src/index.ts", "./wasm/api.js"],
			["packages/webtransport/src/native/recv/helper.ts", "../../wasm.js"],
		]) {
			const res = runStructure({
				[file as string]: `import { x } from "${specifier}";\nexport const y = x;\n`,
			});
			expect(res.status, file).toBe(1);
			expect(res.stderr).toContain("native module imports WASM-only module");
		}
	}, 75_000);

	it("lets portable/portable-native.ts alone bridge native to WASM", () => {
		const res = runStructure({
			"packages/webtransport/src/portable/portable-native.ts":
				'import { x } from "../wasm/api.js";\nexport const y = x;\n',
		});
		expect(res.status, res.stderr).toBe(0);
	}, 25_000);

	it("blocks shared modules from importing either engine, type imports included", () => {
		for (const [specifier, engine] of [
			["../native/addon.js", "native"],
			["../index.js", "native"],
			["../wasm/api.js", "WASM"],
			["../wasm.js", "WASM"],
		]) {
			const res = runStructure({
				"packages/webtransport/src/shared/helper.ts": `import type { X } from "${specifier}";\nexport type Y = X;\n`,
			});
			expect(res.status, specifier).toBe(1);
			expect(res.stderr).toContain(
				`shared module imports ${engine} engine module`,
			);
		}
	}, 100_000);

	it("classifies by directory, not by file name", () => {
		// An index.ts or streams.ts inside the wasm tree is a wasm module, and a
		// wasm-*.ts file outside it is not, so neither import below is an engine
		// crossing.
		const res = runStructure({
			"packages/webtransport/src/wasm/session/index.ts":
				'import { x } from "./streams.js";\nexport const y = x;\n',
			"packages/webtransport/src/wasm/session/streams.ts":
				"export const x = 1;\n",
			"packages/webtransport/src/native/server/helper.ts":
				'import { x } from "../../portable/wasm-named.js";\nexport const y = x;\n',
		});
		expect(res.status, res.stderr).toBe(0);
	}, 25_000);

	it("blocks runtime value back-edges into index.ts while allowing import type", () => {
		const bad = runStructure({
			"packages/webtransport/src/helper.ts":
				'import { createServer } from "./index.js";\nexport const x = createServer;\n',
		});
		expect(bad.status).toBe(1);
		expect(bad.stderr).toContain("runtime value import");

		const good = runStructure({
			"packages/webtransport/src/helper.ts":
				'import type { MetricsSnapshot } from "./index.js";\nexport type Snap = MetricsSnapshot;\n',
		});
		expect(good.status, good.stderr).toBe(0);
	}, 50_000);

	it("rejects runtime import cycles but allows cycles broken by type-only imports", () => {
		const bad = runStructure({
			"packages/webtransport/src/a.ts":
				'import { b } from "./b.js";\nexport const a = () => b;\n',
			"packages/webtransport/src/b.ts":
				'import {\n\ta,\n} from "./a.js";\nexport const b = () => a;\n',
		});
		expect(bad.status).toBe(1);
		expect(bad.stderr).toContain("runtime import cycle");
		expectCycleMembers(bad.stderr);

		const typeOnly = runStructure({
			"packages/webtransport/src/a.ts":
				'import { b } from "./b.js";\nexport const a = () => b;\nexport type A = number;\n',
			"packages/webtransport/src/b.ts":
				'import type { A } from "./a.js";\nexport const b: A = 1;\n',
		});
		expect(typeOnly.status, typeOnly.stderr).toBe(0);

		const typeOnlyExport = runStructure({
			"packages/webtransport/src/a.ts":
				'import { b } from "./b.js";\nexport const a = () => b;\nexport type A = number;\n',
			"packages/webtransport/src/b.ts":
				'export type { A } from "./a.js";\nexport const b = 1;\n',
		});
		expect(typeOnlyExport.status, typeOnlyExport.stderr).toBe(0);
	}, 75_000);

	const runtimeCycleForms: Array<[string, string]> = [
		[
			"inline type specifier",
			'import { type A } from "./a.js";\nexport const b = 1;\n',
		],
		[
			"inline type re-export",
			'export { type A } from "./a.js";\nexport const b = 1;\n',
		],
		[
			"default plus inline type",
			'import x, { type A } from "./a.js";\nexport const b = x;\n',
		],
		[
			"namespace import",
			'import * as ns from "./a.js";\nexport const b = ns;\n',
		],
		[
			"namespace re-export",
			'export * as ns from "./a.js";\nexport const b = 1;\n',
		],
		["star re-export", 'export * from "./a.js";\nexport const b = 1;\n'],
		["side-effect import", 'import "./a.js";\nexport const b = 1;\n'],
	];
	for (const [name, bSource] of runtimeCycleForms) {
		it(`treats ${name} as a runtime cycle edge`, () => {
			const res = runStructure({
				"packages/webtransport/src/a.ts":
					'import { b } from "./b.js";\nexport const a = () => b;\nexport type A = number; export default 1;\n',
				"packages/webtransport/src/b.ts": bSource,
			});
			expect(res.status).toBe(1);
			expectCycleMembers(res.stderr);
		}, 25_000);
	}

	it("blocks inline-type and re-export back-edges into index.ts", () => {
		for (const source of [
			'import { type MetricsSnapshot } from "./index.js";\nexport const x = 1;\n',
			'export { type MetricsSnapshot } from "./index.js";\n',
		]) {
			const res = runStructure({
				"packages/webtransport/src/helper.ts": source,
			});
			expect(res.status).toBe(1);
			expect(res.stderr).toContain("runtime value import");
		}
	}, 50_000);

	it("blocks #[napi] and napi::Env bindings in floored native Rust logic modules", () => {
		const badAttr = runStructure({
			"crates/native/src/session.rs": "#[napi]\npub fn oops() {}\n",
		});
		expect(badAttr.status).toBe(1);
		expect(badAttr.stderr).toContain("floored native logic module");

		const badEnv = runStructure({
			"crates/native/src/server.rs": "pub fn oops(env: Env) { let _ = env; }\n",
		});
		expect(badEnv.status).toBe(1);
		expect(badEnv.stderr).toContain("floored native logic module");

		const commentOnly = runStructure({
			"crates/native/src/server.rs":
				"// Doc comment mentioning #[napi] and napi::Env is allowed.\npub fn ok() {}\n",
		});
		expect(commentOnly.status, commentOnly.stderr).toBe(0);
	}, 75_000);

	it("blocks native runtime crate references inside crates/wasm/src", () => {
		const res = runStructure({
			"crates/wasm/src/bad.rs":
				"pub fn leak() { let _ = tokio::runtime::Builder::new_multi_thread(); }\n",
		});
		expect(res.status).toBe(1);
		expect(res.stderr).toContain("WASM sans-IO crate references");
	}, 25_000);

	const lines301 = Array.from({ length: 301 }, () => "// line").join("\n");
	const cappedRoots: [string, string, string][] = [
		["scripts", "scripts/x.ts", "scripts/x.test.ts"],
		[
			"crates/reference/src",
			"crates/reference/src/foo.rs",
			"crates/reference/src/foo_tests.rs",
		],
		[
			"crates/adversary/src",
			"crates/adversary/src/foo.rs",
			"crates/adversary/src/foo_tests.rs",
		],
	];
	for (const [root, production, testOnly] of cappedRoots) {
		it(`holds production files under ${root} to the 300-line cap`, () => {
			const res = runStructure({ [production]: lines301 });
			expect(res.status).toBe(1);
			expect(res.stderr, "secondary root diagnostic").toContain(
				`${production}: has 301 lines (max 300)`,
			);
		}, 25_000);

		it(`exempts test-only files under ${root} from the cap`, () => {
			const res = runStructure({ [testOnly]: lines301 });
			expect(res.status, res.stderr).toBe(0);
		}, 25_000);
	}
});

describe("resolved structural boundaries", () => {
	it("rejects static import equals aliases across engines", () => {
		const res = runStructure({
			"packages/webtransport/src/native/helper.ts":
				'import engine = require("../wasm"); export const x = engine.x;',
			"packages/webtransport/src/wasm.ts": "export const x = 1;",
		});
		expect(res.status, "static import alias").toBe(1);
		expect(res.stderr).toContain("native module imports WASM-only module");
	}, 25000);
	it("rejects extensionless namespace imports of the facade", () => {
		const res = runStructure({
			"packages/webtransport/src/index.ts": "export const x = 1;",
			"packages/webtransport/src/helper.ts":
				'import * as facade from "./index"; export const x = facade.x;',
		});
		expect(res.status, "namespace facade edge").toBe(1);
		expect(res.stderr).toContain('runtime value import from "./index"');
	}, 25000);
	it("rejects a directory index re-export of the facade", () => {
		const res = runStructure({
			"packages/webtransport/src/index.ts": "export const x = 1;",
			"packages/webtransport/src/shared/helper.ts":
				'export * as facade from "..";',
		});
		expect(res.status, "directory facade edge").toBe(1);
		expect(res.stderr).toContain("shared module imports native engine module");
		expect(res.stderr).toContain('runtime value import from ".."');
	}, 25000);
	it("prefers an extensionless sibling over its index directory", () => {
		const res = runStructure({
			"packages/webtransport/src/native/helper.ts": 'import "../wasm";',
			"packages/webtransport/src/wasm.ts": "export {};",
			"packages/webtransport/src/wasm/index.ts": 'import "../native/helper";',
		});
		expect(res.status).toBe(1);
		expect(res.stderr).toContain("native module imports WASM-only module");
		expect(res.stderr, "sibling precedes directory").not.toContain(
			"runtime import cycle",
		);
	}, 25000);
	it("detects directory cycles through namespace re-exports", () => {
		const res = runStructure({
			"packages/webtransport/src/a.ts": 'export * as b from "./b";',
			"packages/webtransport/src/b/index.ts": 'import "../a";',
		});
		expect(res.status, "resolved directory cycle").toBe(1);
		expect(res.stderr).toContain(
			"runtime import cycle: packages/webtransport/src/a.ts, packages/webtransport/src/b/index.ts",
		);
	}, 25000);
	it("classifies nested index by WASM directory", () => {
		const res = runStructure({
			"packages/webtransport/src/wasm/session/index.ts":
				'import "../../native/addon";',
			"packages/webtransport/src/native/addon.ts": "export {};",
		});
		expect(res.status, "nested index isolation").toBe(1);
		expect(res.stderr).toContain("WASM module imports native-only module");
	}, 25000);

	for (const [label, code] of [
		[
			"grouped Env alias",
			"use napi::{Result, Env as Context}; fn f(cx: Context) {}",
		],
		["namespace Env alias", "use napi as api; fn f(cx: api::Env) {}"],
		["macro alias", "use napi_derive::napi as wrap; #[wrap] fn f() {}"],
		["renamed Env parameter", "fn f(context: &mut Env) {}"],
		["qualified macro", "#[napi_derive::napi] fn f() {}"],
	] as const) {
		it(`rejects ${label} in floored code`, () => {
			const res = runStructure({ "crates/native/src/server.rs": code });
			expect(res.status, `floor violation ${label}`).toBe(1);
			expect(res.stderr).toContain(
				"crates/native/src/server.rs: floored native logic module",
			);
		}, 25000);
	}
	it("allows locally declared Env and unrelated Rust imports", () => {
		const res = runStructure({
			"crates/native/src/server.rs":
				"use napi::{Result, Error}; struct Env; fn f(env: Env) {}",
			"crates/wasm/src/bad.rs":
				'use std::io as rt; const S: &str = "use tokio as rt;"; /* use napi; */',
		});
		expect(res.status, "local Env exemption").toBe(0);
	}, 25000);
	for (const [label, code] of [
		[
			"namespace import",
			"use tokio as rt; fn f() { let _ = rt::runtime::Builder::new_multi_thread(); }",
		],
		["extern crate", "extern crate wtransport as transport;"],
		["group import", "use {std::io, napi as binding};"],
		[
			"spaced path",
			"fn f() { let _ = tokio /* nested */ :: runtime::Builder::new_multi_thread(); }",
		],
	] as const) {
		it(`rejects WASM ${label}`, () => {
			const res = runStructure({ "crates/wasm/src/bad.rs": code });
			expect(res.status, `forbidden WASM ${label}`).toBe(1);
			expect(res.stderr).toContain(
				"crates/wasm/src/bad.rs: WASM sans-IO crate references",
			);
		}, 25000);
	}
	it("allows web_time clocks, Duration and test-only std clocks in crates/wasm/src", () => {
		const res = runStructure({
			"crates/wasm/src/ok.rs":
				'use web_time::{Instant, SystemTime}; use std::time::Duration; thread_local! { static X: u8 = 0; }\n// std::time::Instant::now() in a comment\nfn f() -> web_time::Instant { let _ = "std::thread::spawn"; Instant::now() + Duration::ZERO }\n',
			"crates/wasm/src/ok_tests.rs":
				"fn t() { let _ = std::time::Instant::now(); std::thread::sleep(std::time::Duration::ZERO); }\n",
		});
		expect(res.status, `portable WASM clocks: ${res.stderr}`).toBe(0);
	}, 25000);
	for (const [label, code, found] of [
		[
			"std Instant path",
			"fn f() { let _ = std::time::Instant::now(); }",
			"std::time::Instant",
		],
		[
			"grouped SystemTime",
			"use std::{sync::Mutex, time::{Duration, SystemTime}};",
			"std::time::SystemTime",
		],
		["glob clock import", "use std::time::*;", "std::time::*"],
		[
			"UNIX_EPOCH",
			"const E: u8 = { let _ = std :: time :: UNIX_EPOCH; 0 };",
			"std::time::UNIX_EPOCH",
		],
		[
			"aliased time module",
			"use std::time as clock; fn f() { let _ = clock::Instant::now(); }",
			"std::time as clock::Instant",
		],
		["thread spawn", "fn f() { std::thread::spawn(|| {}); }", "std::thread"],
		["grouped thread import", "use std::{io, thread};", "std::thread"],
		[
			"aliased std thread",
			"use std as s; fn f() { s::thread::yield_now(); }",
			"std as s::thread",
		],
	] as const) {
		it(`rejects a WASM ${label}`, () => {
			const res = runStructure({ "crates/wasm/src/bad.rs": code });
			expect(res.status, `unportable WASM ${label}`).toBe(1);
			expect(res.stderr).toContain(
				`crates/wasm/src/bad.rs: WASM crate uses "${found}"`,
			);
		}, 25000);
	}

	describe("N-API file list", () => {
		const LIST = "scripts/checks/structure/napi-files.json";
		const LISTED = "crates/native/src/listed.rs";
		const NEW = "crates/native/src/new.rs";
		const usesNapi = "pub fn f() -> napi::Result<()> { Ok(()) }\n";

		it("accepts listed files, and mentions in comments, strings and tests", () => {
			const res = runStructure({
				[LIST]: JSON.stringify([LISTED]),
				[LISTED]: usesNapi,
				[NEW]: '// napi::Error\npub const NAME: &str = "napi";\n',
				"crates/native/src/new_tests.rs": usesNapi,
			});
			expect(res.stderr).toBe("");
			expect(res.status).toBe(0);
		}, 25_000);

		it("rejects an unlisted file for every form of reference", () => {
			for (const code of [
				usesNapi,
				"use napi::bindgen_prelude::*;\n",
				"use napi_derive::napi as export;\n",
				"#[napi]\npub fn f() {}\n",
			]) {
				const res = runStructure({ [LIST]: "[]", [NEW]: code });
				expect(res.status, code).toBe(1);
				expect(res.stderr, code).toContain(`${NEW}: references napi`);
			}
		}, 100_000);

		it("rejects entries that are no longer needed", () => {
			const res = runStructure({
				[LIST]: JSON.stringify([LISTED, "crates/native/src/gone.rs"]),
				[LISTED]: "pub fn f() {}\n",
			});
			expect(res.status).toBe(1);
			expect(res.stderr).toContain(`${LISTED}: no longer references napi`);
			expect(res.stderr).toContain("gone.rs: no longer references napi");
		}, 25_000);
	});
});
