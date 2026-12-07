import { afterEach, describe, expect, test } from "bun:test";
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join, resolve } from "node:path";
import {
	buildReports,
	compareReports,
	normalizeDeclaration,
	reachableFiles,
	UPDATE_COMMAND,
	unifiedDiff,
	writeReports,
} from "./check-api-surface.ts";

const SCRIPT = resolve(import.meta.dir, "check-api-surface.ts");
const dirs: string[] = [];

afterEach(() => {
	for (const dir of dirs.splice(0))
		rmSync(dir, { recursive: true, force: true });
});

function fixturePackage(files: Record<string, string>): string {
	const dir = mkdtempSync(join(tmpdir(), "api-surface-"));
	dirs.push(dir);
	const all: Record<string, string> = {
		"package.json": JSON.stringify({
			name: "fixture",
			type: "module",
			exports: {
				".": { import: "./dist/index.js", types: "./dist/index.d.ts" },
				"./extra": { import: "./dist/extra.js", types: "./dist/extra.d.ts" },
			},
		}),
		"tsconfig.build.json": JSON.stringify({
			compilerOptions: {
				declaration: true,
				stripInternal: true,
				outDir: "dist",
				rootDir: "src",
				module: "NodeNext",
				moduleResolution: "NodeNext",
				target: "ES2022",
				strict: true,
				skipLibCheck: true,
				types: [],
			},
			include: ["src/**/*.ts"],
		}),
		"src/extra.ts": "export const extra = 1;\n",
		...files,
	};
	for (const [path, text] of Object.entries(all)) {
		mkdirSync(dirname(join(dir, path)), { recursive: true });
		writeFileSync(join(dir, path), text);
	}
	return dir;
}

describe("normalizeDeclaration", () => {
	test("keeps stability tags and drops every other comment", () => {
		const text = [
			"/**",
			" * Prose that may be reworded freely.",
			" * @experimental Sink surface; may change.",
			" */",
			"export declare function a(): void;",
			"/** @deprecated Use b. */",
			"export declare const old: number;",
			"// a line comment",
			"export type T = { x: string /* inline */ };",
			"//# sourceMappingURL=index.d.ts.map",
			"",
		].join("\n");
		expect(normalizeDeclaration(text)).toBe(
			[
				"/** @experimental */",
				"export declare function a(): void;",
				"/** @deprecated */",
				"export declare const old: number;",
				"export type T = { x: string };",
				"",
			].join("\n"),
		);
	});

	test("does not mistake a comment-like string for a comment", () => {
		expect(normalizeDeclaration('export type P = "a/*b*/c";\n')).toBe(
			'export type P = "a/*b*/c";\n',
		);
	});

	test("is independent of line endings and trailing whitespace", () => {
		const lf = "export type A = {\n    a?: number;\n};\n";
		const crlf = "export type A = {  \r\n    a?: number;\r\n\r\n};\r\n";
		expect(normalizeDeclaration(crlf)).toBe(normalizeDeclaration(lf));
	});
});

describe("reachableFiles", () => {
	test("follows relative imports and re-exports, entry first then sorted", () => {
		const files = new Map([
			[
				"index.d.ts",
				'export { b } from "./z.js";\nimport type { A } from "./a.js";\n',
			],
			[
				"z.d.ts",
				'export type B = import("./sub/c.js").C;\nexport declare const b: B;\n',
			],
			["a.d.ts", "export type A = 1;\n"],
			["sub/c.d.ts", 'import type { A } from "../a.js";\nexport type C = A;\n'],
			["unreached.d.ts", "export type U = 1;\n"],
		]);
		expect(reachableFiles(files, "index.d.ts")).toEqual([
			"index.d.ts",
			"a.d.ts",
			"sub/c.d.ts",
			"z.d.ts",
		]);
	});
});

describe("unifiedDiff", () => {
	test("is empty for equal texts and marks changed lines with context", () => {
		expect(unifiedDiff("a\nb\n", "a\nb\n", "x")).toBe("");
		const diff = unifiedDiff("1\n2\n3\n4\n5\n", "1\n2\nthree\n4\n5\n", "x");
		expect(diff).toContain("@@ -1,");
		expect(diff).toContain("-3\n+three\n");
		expect(diff).toContain(" 2\n");
	});
});

describe("check-api-surface on a fixture package", () => {
	test("detects an optional property becoming required", () => {
		const before = fixturePackage({
			"src/index.ts":
				"export type Options = {\n\t/** How many. */\n\tcount?: number;\n};\nexport function make(o: Options): number {\n\treturn o.count ?? 0;\n}\n",
		});
		const reportDir = join(before, "reports");
		writeReports(reportDir, buildReports(before));
		expect(compareReports(reportDir, buildReports(before))).toEqual([]);

		writeFileSync(
			join(before, "src/index.ts"),
			"export type Options = {\n\t/** How many, now required. */\n\tcount: number;\n};\nexport function make(o: Options): number {\n\treturn o.count;\n}\n",
		);
		const diffs = compareReports(reportDir, buildReports(before));
		expect(diffs).toHaveLength(1);
		expect(diffs[0]).toContain("--- docs/api-surface/root.d.ts.txt");
		expect(diffs[0]).toContain("-    count?: number;\n+    count: number;");
	});

	test("reports a removed entry point and a new @experimental tag", () => {
		const dir = fixturePackage({
			"src/index.ts": "export const a = 1;\n",
		});
		const reportDir = join(dir, "reports");
		writeReports(reportDir, buildReports(dir));
		writeFileSync(
			join(dir, "src/index.ts"),
			"/** @experimental Not settled. */\nexport const a = 1;\n",
		);
		writeFileSync(join(reportDir, "gone.d.ts.txt"), "");
		const diffs = compareReports(reportDir, buildReports(dir));
		expect(diffs.join("\n")).toContain("+/** @experimental */");
		expect(diffs.join("\n")).toContain(
			"docs/api-surface/gone.d.ts.txt: no such entry point",
		);
	});
});

describe("check-api-surface on this repository", () => {
	test("the committed reports match the current declarations", () => {
		const proc = Bun.spawnSync([process.execPath, SCRIPT]);
		const output = `${proc.stdout.toString()}${proc.stderr.toString()}`;
		if (proc.exitCode !== 0)
			throw new Error(`${output}\n(run \`${UPDATE_COMMAND}\` if intended)`);
		expect(output).toContain("entry points match");
	});
});
