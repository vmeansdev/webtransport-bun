#!/usr/bin/env bun
/**
 * Structural & modularity lint for webtransport-bun:
 *  1. Ratcheted file-size limits (300 lines default for production TS/Rust
 *     sources; legacy files above 300 lines are pinned to their current size so
 *     they cannot grow and must drop off the ratchet table as they are split).
 *  2. TypeScript engine-isolation and facade layering rules in
 *     packages/webtransport/src (WASM vs native separation; no value back-edges
 *     into index.ts outside explicit entrypoints).
 *  3. Rust floored-logic vs N-API Env boundary in crates/native/src (floored
 *     modules stay free of #[napi] and napi::Env bindings).
 *  4. WASM sans-IO crate purity in crates/wasm/src (no napi/tokio/wtransport).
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
const IS_SYNTHETIC_ROOT = rootOverride !== undefined;

export const DEFAULT_MAX_LINES = 300;

/**
 * Legacy production files currently above DEFAULT_MAX_LINES.
 * Ratchet rules:
 *  - No listed file may grow past its pinned line ceiling.
 *  - When a file is refactored down to <= DEFAULT_MAX_LINES (or deleted), remove
 *    its entry here so the ratchet only tightens over time.
 */
export const FILE_LINE_RATCHETS: Record<string, number> = {
	"packages/webtransport/src/index.ts": 5666,
	"crates/wasm/src/endpoint.rs": 5356,
	"crates/native/src/client_stream.rs": 4752,
	"crates/native/src/client.rs": 4265,
	"crates/wasm/src/h3.rs": 3094,
	"crates/native/src/udp_send_batch.rs": 2952,
	"packages/webtransport/src/backend.ts": 2866,
	"crates/native/src/session.rs": 2755,
	"crates/wasm/src/governor.rs": 2510,
	"crates/native/src/stream_sink.rs": 2358,
	"crates/native/src/lib.rs": 2274,
	"crates/native/src/egress_pacer.rs": 1885,
	"crates/native/src/server.rs": 1656,
	"crates/native/src/session_registry.rs": 1411,
	"packages/webtransport/src/backend-wasm.ts": 1291,
	"crates/native/src/datagram_reflector.rs": 1129,
	"crates/wasm/src/bridge.rs": 1033,
	"crates/native/src/read_group.rs": 1015,
	"crates/native/src/server_tls.rs": 996,
	"crates/native/src/server_metrics.rs": 946,
	"packages/webtransport/src/wasm-webtransport.ts": 917,
	"crates/wasm/src/ticket_store.rs": 904,
	"crates/native/src/send_path_diagnostics.rs": 892,
	"crates/native/src/server_napi.rs": 881,
	"crates/native/src/rate_limit.rs": 853,
	"crates/native/src/zero_rtt.rs": 840,
	"crates/wasm/src/capsule.rs": 815,
	"crates/native/src/server_spawn.rs": 791,
	"crates/wasm/src/server_tls.rs": 767,
	"crates/wasm/src/flow_control.rs": 741,
	"packages/webtransport/src/streams.ts": 704,
	"packages/webtransport/src/read-group.ts": 648,
	"crates/wasm/src/verify.rs": 645,
	"crates/native/src/payload_buffer.rs": 636,
	"crates/wasm/src/event.rs": 584,
	"crates/native/src/spawn_tracked.rs": 558,
	"crates/native/src/quic_lb.rs": 517,
	"crates/native/src/session_napi.rs": 516,
	"crates/native/src/client_pool.rs": 480,
	"crates/native/src/limits.rs": 477,
	"packages/webtransport/src/wasm-create-server.ts": 453,
	"crates/native/src/reuseport_steering.rs": 436,
	"packages/webtransport/src/sink-ring-writer.ts": 419,
	"crates/native/src/metrics.rs": 357,
	"packages/webtransport/src/datagram-mirror.ts": 335,
	"crates/native/src/error.rs": 335,
	"packages/webtransport/src/ticket-store-hosts.ts": 333,
	"crates/native/src/datagram_mirror.rs": 331,
};

const SOURCE_ROOTS = [
	{ dir: "packages/webtransport/src", ext: ".ts" },
	{ dir: "crates/native/src", ext: ".rs" },
	{ dir: "crates/wasm/src", ext: ".rs" },
] as const;

const FLOORED_NATIVE_LOGIC_FILES = new Set([
	"crates/native/src/limits.rs",
	"crates/native/src/server.rs",
	"crates/native/src/session.rs",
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
		relPosix.includes("/tests/")
	);
}

function isWasmTsModule(relFromSrc: string): boolean {
	const name = basename(relFromSrc);
	return WASM_TS_EXACT.has(name) || name.startsWith("wasm-");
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
	const seenRatchets = new Set<string>();
	for (const { dir, ext } of SOURCE_ROOTS) {
		const rootDir = resolve(ROOT, dir);
		for (const fullPath of listFiles(rootDir, ext)) {
			const relPosix = toPosix(relative(ROOT, fullPath));
			if (isTestOnlySource(relPosix)) continue;
			const text = readFileSync(fullPath, "utf8");
			const lineCount = text.split("\n").length;
			const ratchet = FILE_LINE_RATCHETS[relPosix];
			if (ratchet !== undefined) {
				seenRatchets.add(relPosix);
				if (lineCount > ratchet) {
					report(
						relPosix,
						`has ${lineCount} lines, exceeding its ratcheted ceiling of ${ratchet} lines. Split cohesive logic into focused submodules instead of growing this legacy monolith.`,
					);
				} else if (!IS_SYNTHETIC_ROOT && lineCount <= DEFAULT_MAX_LINES) {
					report(
						relPosix,
						`has shrunk to ${lineCount} lines (<= ${DEFAULT_MAX_LINES}). Remove its obsolete entry from FILE_LINE_RATCHETS in scripts/check-structure.ts.`,
					);
				}
			} else if (lineCount > DEFAULT_MAX_LINES) {
				report(
					relPosix,
					`has ${lineCount} lines (max ${DEFAULT_MAX_LINES}). Extract focused submodules so each file stays readable and easy for agents to navigate.`,
				);
			}
		}
	}

	if (!IS_SYNTHETIC_ROOT) {
		for (const ratcheted of Object.keys(FILE_LINE_RATCHETS)) {
			if (!seenRatchets.has(ratcheted)) {
				report(
					ratcheted,
					"is listed in FILE_LINE_RATCHETS in scripts/check-structure.ts but no longer exists. Remove the stale ratchet entry.",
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
					isTypeOnly: Boolean(node.isTypeOnly),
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
checkRustBoundaries();

if (violations.length > 0) {
	for (const violation of violations) {
		console.error(`${violation.location}: ${violation.message}`);
	}
	console.error(`structural check failed (${violations.length} violation(s))`);
	process.exit(1);
}

console.log("structural check passed");
