import { basename, relative, resolve } from "node:path";
import {
	ALLOWED_INDEX_VALUE_IMPORTERS,
	NATIVE_TS_EXACT,
	WASM_TS_EXACT,
} from "./config.ts";
import { listFiles, toPosix } from "./files.ts";
import { report } from "./report.ts";
import { ROOT } from "./root.ts";
import { collectTsImports } from "./ts-imports.ts";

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

export function checkTsLayering(): void {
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
			if (
				fromNative &&
				toWasm &&
				relFromSrc !== "portable/portable-native.ts"
			) {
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
