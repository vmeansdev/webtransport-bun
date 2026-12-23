#!/usr/bin/env bun
/**
 * Structural & modularity lint for webtransport-bun:
 *  1. Hard file-size ceiling (300 lines max for every production TS/Rust
 *     source across packages/webtransport/src, crates/core/src, crates/ffi/src, crates/native/src, crates/wasm/src,
 *     scripts, crates/reference/src, crates/adversary/src).
 *  2. TypeScript engine-isolation and facade layering rules in
 *     packages/webtransport/src (WASM vs native separation; no value back-edges
 *     into index.ts outside explicit entrypoints).
 *  3. Rust floored-logic vs N-API Env boundary in crates/core/src (floored
 *     modules stay free of #[napi] and napi::Env bindings).
 *  4. WASM sans-IO crate purity in crates/wasm/src (no napi/tokio/wtransport)
 *     and wasm32 portability (no std clocks or threads outside test sources).
 *  5. The generic core in crates/core/src names no language binding, reads no
 *     environment, writes no stdout or stderr and never ends the process.
 *  6. No runtime (value) import cycles among packages/webtransport/src modules.
 */
import { resolve } from "node:path";
import { checkCoreBoundary } from "./checks/structure/core-boundary.ts";
import { checkFileSizes } from "./checks/structure/line-cap.ts";
import { violations } from "./checks/structure/report.ts";
import { ROOT, rootOverride } from "./checks/structure/root.ts";
import {
	checkRustBoundaries,
	checkWasmPortability,
} from "./checks/structure/rust-boundaries.ts";
import { checkTsRuntimeCycles } from "./checks/structure/ts-cycles.ts";
import { readTsImports } from "./checks/structure/ts-imports.ts";
import { checkTsLayering } from "./checks/structure/ts-layering.ts";

if (process.env.CHECK_STRUCTURE_ROOT && rootOverride === undefined) {
	console.error(
		"check-structure: ignoring CHECK_STRUCTURE_ROOT (set CHECK_STRUCTURE_ROOT_UNSAFE_TEST_SEAM=1 to honor it in tests)",
	);
}

export { DEFAULT_MAX_LINES } from "./checks/structure/config.ts";

checkFileSizes();
const imports = readTsImports(resolve(ROOT, "packages/webtransport/src"));
checkTsLayering(imports);
checkTsRuntimeCycles(imports);
checkRustBoundaries();
checkCoreBoundary();
checkWasmPortability();

if (violations.length > 0) {
	for (const violation of violations) {
		console.error(`${violation.location}: ${violation.message}`);
	}
	console.error(`structural check failed (${violations.length} violation(s))`);
	process.exit(1);
}

console.log("structural check passed");
