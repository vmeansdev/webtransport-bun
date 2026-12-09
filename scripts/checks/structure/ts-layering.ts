import { relative, resolve } from "node:path";
import {
	ALLOWED_INDEX_VALUE_IMPORTERS,
	NATIVE_TS_DIR,
	NATIVE_TS_FILES,
	NEUTRAL_TS_DIR,
	WASM_TS_DIR,
	WASM_TS_FILES,
} from "./config.ts";
import { listFiles, toPosix } from "./files.ts";
import { report } from "./report.ts";
import { ROOT } from "./root.ts";
import { collectTsImports } from "./ts-imports.ts";

export function isWasmTsModule(relFromSrc: string): boolean {
	return relFromSrc.startsWith(WASM_TS_DIR) || WASM_TS_FILES.has(relFromSrc);
}

export function isNativeTsModule(relFromSrc: string): boolean {
	return (
		relFromSrc.startsWith(NATIVE_TS_DIR) || NATIVE_TS_FILES.has(relFromSrc)
	);
}

export function checkTsLayering(): void {
	const srcRoot = resolve(ROOT, "packages/webtransport/src");
	for (const fullPath of listFiles(srcRoot, ".ts")) {
		const relPosix = toPosix(relative(ROOT, fullPath));
		const relFromSrc = toPosix(relative(srcRoot, fullPath));
		const fromWasm = isWasmTsModule(relFromSrc);
		const fromNative = isNativeTsModule(relFromSrc);
		const fromNeutral = relFromSrc.startsWith(NEUTRAL_TS_DIR);

		for (const edge of collectTsImports(srcRoot, fullPath)) {
			const toWasm = isWasmTsModule(edge.targetRelFromSrc);
			const toNative = isNativeTsModule(edge.targetRelFromSrc);

			if (fromWasm && toNative) {
				report(
					relPosix,
					`WASM module imports native-only module "${edge.specifier}". Keep the /wasm engine free of native addon dependencies; move shared types/helpers into src/shared/.`,
				);
			}
			if (
				fromNative &&
				toWasm &&
				relFromSrc !== "portable/portable-native.ts"
			) {
				report(
					relPosix,
					`native module imports WASM-only module "${edge.specifier}". Keep native and WASM engines decoupled; share common contracts via src/shared/.`,
				);
			}
			if (fromNeutral && (toWasm || toNative)) {
				report(
					relPosix,
					`shared module imports ${toWasm ? "WASM" : "native"} engine module "${edge.specifier}". src/shared/ is imported by both engines and must import neither.`,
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
