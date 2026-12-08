#!/usr/bin/env bun
/**
 * Structural & modularity lint for webtransport-bun:
 *  1. Hard file-size ceiling (300 lines max for every production TS/Rust
 *     source across packages/webtransport/src, crates/native/src, crates/wasm/src).
 *  2. TypeScript engine-isolation and facade layering rules in
 *     packages/webtransport/src (WASM vs native separation; no value back-edges
 *     into index.ts outside explicit entrypoints).
 *  3. Rust floored-logic vs N-API Env boundary in crates/native/src (floored
 *     modules stay free of #[napi] and napi::Env bindings).
 *  4. WASM sans-IO crate purity in crates/wasm/src (no napi/tokio/wtransport).
 *  5. No runtime (value) import cycles among packages/webtransport/src modules.
 */

import { existsSync, readdirSync, readFileSync } from "node:fs";
import { basename, dirname, relative, resolve, sep } from "node:path";
import ts from "typescript";

const rootOverride =
	process.env.CHECK_STRUCTURE_ROOT_UNSAFE_TEST_SEAM === "1"
		? process.env.CHECK_STRUCTURE_ROOT
		: undefined;
if (process.env.CHECK_STRUCTURE_ROOT && rootOverride === undefined) {
	console.error(
		"check-structure: ignoring CHECK_STRUCTURE_ROOT (set CHECK_STRUCTURE_ROOT_UNSAFE_TEST_SEAM=1 to honor it in tests)",
	);
}
const ROOT = resolve(rootOverride ?? resolve(import.meta.dir, ".."));

export const DEFAULT_MAX_LINES = 300;

const SOURCE_ROOTS = [
	{ dir: "packages/webtransport/src", ext: ".ts" },
	{ dir: "crates/native/src", ext: ".rs" },
	{ dir: "crates/wasm/src", ext: ".rs" },
] as const;

const FLOORED_NATIVE_LOGIC_FILES = new Set([
	"crates/native/src/limits.rs",
	"crates/native/src/server.rs",
	"crates/native/src/server/drain.rs",
	"crates/native/src/server/tls_rotation.rs",
	"crates/native/src/session.rs",
	"crates/native/src/session/datagrams_recv.rs",
	"crates/native/src/session/datagrams_send.rs",
	"crates/native/src/session/stream_discard.rs",
	"crates/native/src/session/streams.rs",
	"crates/native/src/spawn_tracked.rs",
]);

const ALLOWED_INDEX_VALUE_IMPORTERS = new Set([
	"packages/webtransport/src/internal.ts",
	"packages/webtransport/src/portable-native.ts",
]);

const WASM_TS_EXACT = new Set([
	"wasm.ts",
	"backend.ts",
	"backend-wasm.ts",
	"direct-sockets.ts",
	"bun-udp.ts",
	"ticket-store-hosts.ts",
	"webtransport-like-wasm.ts",
]);

const NATIVE_TS_EXACT = new Set([
	"index.ts",
	"native-loader.ts",
	"native-readable.ts",
	"read-group.ts",
	"streams.ts",
	"server-close.ts",
	"server-internals.ts",
	"datagram-mirror.ts",
	"portable-native.ts",
	"webtransport-like-native.ts",
]);

type Violation = { location: string; message: string };
const violations: Violation[] = [];

function report(location: string, message: string): void {
	violations.push({ location, message });
}

function toPosix(path: string): string {
	return path.split(sep).join("/");
}

function listFiles(dir: string, ext: string): string[] {
	if (!existsSync(dir)) return [];
	const out: string[] = [];
	for (const entry of readdirSync(dir, { withFileTypes: true })) {
		const full = resolve(dir, entry.name);
		if (entry.isDirectory()) {
			out.push(...listFiles(full, ext));
		} else if (entry.isFile() && entry.name.endsWith(ext)) {
			out.push(full);
		}
	}
	return out.sort();
}

function isTestOnlySource(relPosix: string): boolean {
	const name = basename(relPosix);
	return (
		name.endsWith("_tests.rs") ||
		name.endsWith(".test.ts") ||
		relPosix.includes("/tests/") ||
		isInRustTestModuleDir(relPosix)
	);
}

// foo_tests/topic.rs counts as test-only only when the coordinator foo_tests.rs
// sits next to the directory, so a stray x_tests/ cannot exempt production code.
function isInRustTestModuleDir(relPosix: string): boolean {
	if (!relPosix.endsWith(".rs")) return false;
	const parts = relPosix.split("/");
	for (let i = 1; i < parts.length - 1; i++) {
		if (!parts[i]?.endsWith("_tests")) continue;
		const coordinator = `${parts.slice(0, i + 1).join("/")}.rs`;
		if (existsSync(resolve(ROOT, coordinator))) return true;
	}
	return false;
}

function isWasmTsModule(relFromSrc: string): boolean {
	const name = basename(relFromSrc);
	return (
		WASM_TS_EXACT.has(name) ||
		relFromSrc.startsWith("wasm/") ||
		relFromSrc.startsWith("backend/") ||
		name.startsWith("wasm-")
	);
}

function isNativeTsModule(relFromSrc: string): boolean {
	const name = basename(relFromSrc);
	return (
		NATIVE_TS_EXACT.has(name) ||
		relFromSrc.startsWith("native/") ||
		name.startsWith("native-")
	);
}

function stripRustCommentsAndStrings(source: string): string {
	let out = "";
	let i = 0;
	let blockDepth = 0;
	while (i < source.length) {
		const ch = source[i];
		const next = source[i + 1];
		if (blockDepth > 0) {
			if (ch === "/" && next === "*") {
				blockDepth += 1;
				i += 2;
			} else if (ch === "*" && next === "/") {
				blockDepth -= 1;
				i += 2;
			} else {
				if (ch === "\n") out += "\n";
				i += 1;
			}
			continue;
		}
		if (ch === "/" && next === "/") {
			while (i < source.length && source[i] !== "\n") i += 1;
			continue;
		}
		if (ch === "/" && next === "*") {
			blockDepth = 1;
			i += 2;
			continue;
		}
		if (ch === '"') {
			out += '""';
			i += 1;
			while (i < source.length) {
				if (source[i] === "\\") {
					i += 2;
					continue;
				}
				if (source[i] === '"') {
					i += 1;
					break;
				}
				if (source[i] === "\n") out += "\n";
				i += 1;
			}
			continue;
		}
		out += ch;
		i += 1;
	}
	return out;
}

function checkFileSizes(): void {
	for (const { dir, ext } of SOURCE_ROOTS) {
		const rootDir = resolve(ROOT, dir);
		for (const fullPath of listFiles(rootDir, ext)) {
			const relPosix = toPosix(relative(ROOT, fullPath));
			if (isTestOnlySource(relPosix)) continue;
			const text = readFileSync(fullPath, "utf8");
			const lineCount = text.split("\n").length;
			if (lineCount > DEFAULT_MAX_LINES) {
				report(
					relPosix,
					`has ${lineCount} lines (max ${DEFAULT_MAX_LINES}). Extract focused submodules so each file stays readable and easy for agents to navigate.`,
				);
			}
		}
	}
}

type TsImportEdge = {
	specifier: string;
	targetRelFromSrc: string;
	isTypeOnly: boolean;
};

function resolveTsRelativeImport(
	srcRoot: string,
	fromFile: string,
	specifier: string,
): string | null {
	if (!specifier.startsWith(".")) return null;
	const base = resolve(dirname(fromFile), specifier);
	const candidates = [
		base.replace(/\.js$/, ".ts"),
		`${base}.ts`,
		resolve(base, "index.ts"),
	];
	for (const candidate of candidates) {
		const rel = toPosix(relative(srcRoot, candidate));
		if (!rel.startsWith("..")) return rel;
	}
	return null;
}

function collectTsImports(srcRoot: string, filePath: string): TsImportEdge[] {
	const text = readFileSync(filePath, "utf8");
	const sf = ts.createSourceFile(
		filePath,
		text,
		ts.ScriptTarget.Latest,
		true,
		ts.ScriptKind.TS,
	);
	const edges: TsImportEdge[] = [];
	const visit = (node: ts.Node) => {
		if (
			ts.isImportDeclaration(node) &&
			ts.isStringLiteral(node.moduleSpecifier)
		) {
			const spec = node.moduleSpecifier.text;
			const target = resolveTsRelativeImport(srcRoot, filePath, spec);
			if (target) {
				const clause = node.importClause;
				const isTypeOnly =
					Boolean(clause?.isTypeOnly) ||
					(!clause?.name &&
						Boolean(
							clause?.namedBindings &&
								ts.isNamedImports(clause.namedBindings) &&
								clause.namedBindings.elements.length > 0 &&
								clause.namedBindings.elements.every((el) => el.isTypeOnly),
						));
				edges.push({ specifier: spec, targetRelFromSrc: target, isTypeOnly });
			}
		} else if (
			ts.isExportDeclaration(node) &&
			node.moduleSpecifier &&
			ts.isStringLiteral(node.moduleSpecifier)
		) {
			const spec = node.moduleSpecifier.text;
			const target = resolveTsRelativeImport(srcRoot, filePath, spec);
			if (target) {
				edges.push({
					specifier: spec,
					targetRelFromSrc: target,
					isTypeOnly:
						Boolean(node.isTypeOnly) ||
						Boolean(
							node.exportClause &&
								ts.isNamedExports(node.exportClause) &&
								node.exportClause.elements.length > 0 &&
								node.exportClause.elements.every((el) => el.isTypeOnly),
						),
				});
			}
		}
		ts.forEachChild(node, visit);
	};
	visit(sf);
	return edges;
}

function checkTsLayering(): void {
	const srcRoot = resolve(ROOT, "packages/webtransport/src");
	for (const fullPath of listFiles(srcRoot, ".ts")) {
		const relPosix = toPosix(relative(ROOT, fullPath));
		const relFromSrc = toPosix(relative(srcRoot, fullPath));
		const fromWasm = isWasmTsModule(relFromSrc);
		const fromNative = isNativeTsModule(relFromSrc);

		for (const edge of collectTsImports(srcRoot, fullPath)) {
			const toWasm = isWasmTsModule(edge.targetRelFromSrc);
			const toNative = isNativeTsModule(edge.targetRelFromSrc);

			if (fromWasm && toNative) {
				report(
					relPosix,
					`WASM module imports native-only module "${edge.specifier}". Keep the /wasm engine free of native addon dependencies; move shared types/helpers into a neutral module (e.g. types.ts, errors.ts, shared.ts).`,
				);
			}
			if (fromNative && toWasm && relFromSrc !== "portable-native.ts") {
				report(
					relPosix,
					`native module imports WASM-only module "${edge.specifier}". Keep native and WASM engines decoupled; share common contracts via neutral modules (types.ts, errors.ts, w3c-client-options.ts).`,
				);
			}
			if (
				edge.targetRelFromSrc === "index.ts" &&
				!edge.isTypeOnly &&
				!ALLOWED_INDEX_VALUE_IMPORTERS.has(relPosix)
			) {
				report(
					relPosix,
					`has a runtime value import from "${edge.specifier}". Avoid circular back-edges into index.ts: move shared runtime code into a lower-level module or use "import type".`,
				);
			}
		}
	}
}

function resolveToKnownFile(
	known: Set<string>,
	fromFile: string,
	specifier: string,
): string | null {
	if (!specifier.startsWith(".")) return null;
	const base = resolve(dirname(fromFile), specifier);
	const candidates = [
		base.replace(/\.js$/, ".ts"),
		`${base}.ts`,
		resolve(base, "index.ts"),
	];
	return candidates.find((candidate) => known.has(candidate)) ?? null;
}

function stronglyConnectedComponents(
	graph: Map<string, Set<string>>,
): string[][] {
	let counter = 0;
	const stack: string[] = [];
	const onStack = new Set<string>();
	const index = new Map<string, number>();
	const low = new Map<string, number>();
	const components: string[][] = [];
	const visit = (v: string): void => {
		index.set(v, counter);
		low.set(v, counter);
		counter += 1;
		stack.push(v);
		onStack.add(v);
		for (const w of graph.get(v) ?? []) {
			if (!index.has(w)) {
				visit(w);
				low.set(v, Math.min(low.get(v) as number, low.get(w) as number));
			} else if (onStack.has(w)) {
				low.set(v, Math.min(low.get(v) as number, index.get(w) as number));
			}
		}
		if (low.get(v) !== index.get(v)) return;
		const component: string[] = [];
		let w: string | undefined;
		do {
			w = stack.pop();
			if (w === undefined) break;
			onStack.delete(w);
			component.push(w);
		} while (w !== v);
		if (component.length > 1 || graph.get(v)?.has(v))
			components.push(component);
	};
	for (const v of graph.keys()) if (!index.has(v)) visit(v);
	return components;
}

function checkTsRuntimeCycles(): void {
	const srcRoot = resolve(ROOT, "packages/webtransport/src");
	const files = listFiles(srcRoot, ".ts").filter(
		(f) => !isTestOnlySource(toPosix(relative(ROOT, f))),
	);
	const known = new Set(files);
	const graph = new Map<string, Set<string>>();
	for (const file of files) {
		const targets = new Set<string>();
		for (const edge of collectTsImports(srcRoot, file)) {
			if (edge.isTypeOnly) continue;
			const target = resolveToKnownFile(known, file, edge.specifier);
			if (target) targets.add(target);
		}
		graph.set(file, targets);
	}
	for (const component of stronglyConnectedComponents(graph)) {
		const members = component.map((f) => toPosix(relative(ROOT, f))).sort();
		report(
			members[0] as string,
			`is part of a runtime import cycle: ${members.join(", ")}. Break it by moving shared code into a lower-level module or by using "import type".`,
		);
	}
}

function checkRustBoundaries(): void {
	for (const relPosix of FLOORED_NATIVE_LOGIC_FILES) {
		const fullPath = resolve(ROOT, relPosix);
		if (!existsSync(fullPath)) continue;
		const code = stripRustCommentsAndStrings(readFileSync(fullPath, "utf8"));
		if (
			/#\s*\[\s*napi\b/.test(code) ||
			/\bnapi::Env\b|\benv\s*:\s*Env\b/.test(code)
		) {
			report(
				relPosix,
				"floored native logic module contains #[napi] or napi::Env wrapper code. Move N-API bindings into *_napi.rs so scripts/check-llvm-cov-floors.py stays honest.",
			);
		}
	}

	const wasmRoot = resolve(ROOT, "crates/wasm/src");
	for (const fullPath of listFiles(wasmRoot, ".rs")) {
		const relPosix = toPosix(relative(ROOT, fullPath));
		if (isTestOnlySource(relPosix)) continue;
		const code = stripRustCommentsAndStrings(readFileSync(fullPath, "utf8"));
		const forbidden = code.match(/\b(napi|tokio|wtransport)::/);
		if (forbidden) {
			report(
				relPosix,
				`WASM sans-IO crate references "${forbidden[0]}". crates/wasm must stay free of native runtime crates (napi, tokio, wtransport).`,
			);
		}
	}
}

checkFileSizes();
checkTsLayering();
checkTsRuntimeCycles();
checkRustBoundaries();

if (violations.length > 0) {
	for (const violation of violations) {
		console.error(`${violation.location}: ${violation.message}`);
	}
	console.error(`structural check failed (${violations.length} violation(s))`);
	process.exit(1);
}

console.log("structural check passed");
