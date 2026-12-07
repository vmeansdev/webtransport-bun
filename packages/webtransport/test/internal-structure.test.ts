import { afterEach, describe, expect, it } from "bun:test";
import { spawnSync } from "node:child_process";
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";

const PROJECT_ROOT = join(import.meta.dir, "..", "..", "..");
const tempRoots: string[] = [];

afterEach(() => {
	for (const root of tempRoots.splice(0)) {
		rmSync(root, { recursive: true, force: true });
	}
});

function runStructure(files?: Record<string, string>) {
	if (!files) {
		return spawnSync(process.execPath, ["scripts/check-structure.ts"], {
			cwd: PROJECT_ROOT,
			encoding: "utf8",
		});
	}
	const root = mkdtempSync(join(tmpdir(), "wt-structure-"));
	tempRoots.push(root);
	for (const [relPath, content] of Object.entries(files)) {
		const full = join(root, relPath);
		mkdirSync(dirname(full), { recursive: true });
		writeFileSync(full, content);
	}
	return spawnSync(process.execPath, ["scripts/check-structure.ts"], {
		cwd: PROJECT_ROOT,
		env: {
			...process.env,
			CHECK_STRUCTURE_ROOT: root,
			CHECK_STRUCTURE_ROOT_UNSAFE_TEST_SEAM: "1",
		},
		encoding: "utf8",
	});
}

describe("structural and modularity policy", () => {
	it("passes on the real repository", () => {
		const res = runStructure();
		expect(res.status, res.stderr).toBe(0);
		expect(res.stdout).toContain("structural check passed");
	});

	it("rejects new production files above the 1,200-line ceiling", () => {
		const tooLong = Array.from(
			{ length: 1205 },
			(_, i) => `export const v${i} = ${i};`,
		).join("\n");
		const res = runStructure({
			"packages/webtransport/src/too-big.ts": tooLong,
		});
		expect(res.status).toBe(1);
		expect(res.stderr).toContain("packages/webtransport/src/too-big.ts");
		expect(res.stderr).toContain("max 1200");
	});

	it("rejects a ratcheted legacy file that grows past its pinned ceiling", () => {
		const grown = Array.from({ length: 5700 }, () => "// line").join("\n");
		const res = runStructure({
			"packages/webtransport/src/index.ts": grown,
		});
		expect(res.status).toBe(1);
		expect(res.stderr).toContain("packages/webtransport/src/index.ts");
		expect(res.stderr).toContain("ratcheted ceiling");
	});

	it("exempts *_tests.rs test-only Rust files from the production line cap", () => {
		const bigTests = Array.from({ length: 2000 }, () => "// test line").join(
			"\n",
		);
		const res = runStructure({
			"crates/wasm/src/foo_tests.rs": bigTests,
		});
		expect(res.status, res.stderr).toBe(0);
	});

	it("blocks WASM TypeScript modules from importing native-only modules", () => {
		const res = runStructure({
			"packages/webtransport/src/wasm-helper.ts":
				'import { loadNative } from "./native-loader.js";\nexport const x = loadNative;\n',
		});
		expect(res.status).toBe(1);
		expect(res.stderr).toContain("WASM module imports native-only module");
	});

	it("blocks native TypeScript modules from importing WASM-only modules", () => {
		const res = runStructure({
			"packages/webtransport/src/streams.ts":
				'import { something } from "./wasm-webtransport.js";\nexport const x = something;\n',
		});
		expect(res.status).toBe(1);
		expect(res.stderr).toContain("native module imports WASM-only module");
	});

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
	});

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
	});

	it("blocks native runtime crate references inside crates/wasm/src", () => {
		const res = runStructure({
			"crates/wasm/src/bad.rs":
				"pub fn leak() { let _ = tokio::runtime::Builder::new_multi_thread(); }\n",
		});
		expect(res.status).toBe(1);
		expect(res.stderr).toContain("WASM sans-IO crate references");
	});
});
