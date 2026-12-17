import { afterAll, expect, test } from "bun:test";
import {
	copyFileSync,
	mkdirSync,
	mkdtempSync,
	rmSync,
	symlinkSync,
	writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { fileURLToPath } from "node:url";

// A wasm build whose ring C code was not compiled for wasm32 leaves
// `require("env")` in the glue. loadWasmModule() must surface that load error
// instead of reporting the artifact as missing.
const root = mkdtempSync(join(tmpdir(), "wt-load-wasm-"));
afterAll(() => rmSync(root, { recursive: true, force: true }));

// Keep each relative glue import isolated without recursively copying the
// entire package twice under the test deadline. The entry point is real.
function stageEntry(base: string) {
	const source = fileURLToPath(new URL("../../src", import.meta.url));
	const dest = join(base, "src");
	mkdirSync(dest, { recursive: true });
	copyFileSync(join(source, "wasm.ts"), join(dest, "wasm.ts"));
	for (const dir of ["wasm", "shared"]) {
		symlinkSync(
			join(source, dir),
			join(dest, dir),
			process.platform === "win32" ? "junction" : "dir",
		);
	}
}

test("loadWasmModule reports why a present wasm-dist artifact failed to load", async () => {
	stageEntry(root);
	const glueDir = join(root, "wasm-dist", "node");
	mkdirSync(glueDir, { recursive: true });
	writeFileSync(
		join(glueDir, "package.json"),
		'{"private":true,"type":"commonjs"}\n',
	);
	writeFileSync(
		join(glueDir, "webtransport_wasm.js"),
		'const import1 = require("env");\nmodule.exports = {};\n',
	);

	const { loadWasmModule } = await import(join(root, "src", "wasm.ts"));
	const err = await loadWasmModule().then(
		() => null,
		(e: unknown) => e,
	);
	expect(err).toBeInstanceOf(Error);
	const message = (err as Error).message;
	expect(message).toContain("build:wasm:dist");
	expect(message).toMatch(/['"]env['"]/);
	expect(message).not.toContain("not found:");
});

test("loadWasmModule retains the cause's message when its string conversion differs", async () => {
	const isolated = join(root, "message");
	stageEntry(isolated);
	const glue = join(isolated, "wasm-dist", "node");
	mkdirSync(glue, { recursive: true });
	writeFileSync(
		join(glue, "webtransport_wasm.js"),
		'throw { message: "injected loader failure", toString(){return "opaque"} };',
	);
	const { loadWasmModule } = await import(join(isolated, "src", "wasm.ts"));
	await expect(loadWasmModule()).rejects.toThrow("injected loader failure");
});
