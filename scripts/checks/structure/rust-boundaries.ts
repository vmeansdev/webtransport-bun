import { existsSync, readFileSync } from "node:fs";
import { relative, resolve } from "node:path";
import { FLOORED_NATIVE_LOGIC_FILES } from "./config.ts";
import { isTestOnlySource, listFiles, toPosix } from "./files.ts";
import { report } from "./report.ts";
import { ROOT } from "./root.ts";
import { containsNapiWrapper, rustImports } from "./rust-imports.ts";

export function stripRustCommentsAndStrings(source: string): string {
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

export function checkRustBoundaries(): void {
	for (const relPosix of FLOORED_NATIVE_LOGIC_FILES) {
		const fullPath = resolve(ROOT, relPosix);
		if (!existsSync(fullPath)) continue;
		const code = stripRustCommentsAndStrings(readFileSync(fullPath, "utf8"));
		if (containsNapiWrapper(code)) {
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
		const forbidden =
			code.match(/\b(napi|tokio|wtransport)\s*::/)?.[0] ??
			rustImports(code).find(({ path }) =>
				/^(?:napi|tokio|wtransport)$/.test(path),
			)?.path;
		if (forbidden) {
			report(
				relPosix,
				`WASM sans-IO crate references "${forbidden}". crates/wasm must stay free of native runtime crates (napi, tokio, wtransport).`,
			);
		}
	}
}

// std's clocks panic and its threads do not exist on wasm32-unknown-unknown.
// web_time is std::time on native targets and the browser clock on wasm.
const WASM_STD_CLOCK = /^std::time::(?:Instant|SystemTime|UNIX_EPOCH|\*)$/;
const WASM_STD_THREAD = /^std::thread(?:::|$)/;

function wasmUnportable(code: string): string | undefined {
	const direct = code.match(
		/\bstd\s*::\s*(?:time\s*::\s*(?:Instant|SystemTime|UNIX_EPOCH)|thread)\b/,
	)?.[0];
	if (direct) return direct.replace(/\s+/g, "");
	for (const { path, local } of rustImports(code)) {
		if (WASM_STD_CLOCK.test(path) || WASM_STD_THREAD.test(path)) return path;
		if (!/^\w+$/.test(local)) continue;
		const via =
			path === "std"
				? `${local}\\s*::\\s*(?:time\\s*::\\s*(?:Instant|SystemTime|UNIX_EPOCH)|thread)\\b`
				: path === "std::time"
					? `${local}\\s*::\\s*(?:Instant|SystemTime|UNIX_EPOCH)\\b`
					: undefined;
		const found = via && code.match(new RegExp(`\\b${via}`))?.[0];
		if (found) return `${path} as ${found.replace(/\s+/g, "")}`;
	}
	return undefined;
}

export function checkWasmPortability(): void {
	const wasmRoot = resolve(ROOT, "crates/wasm/src");
	for (const fullPath of listFiles(wasmRoot, ".rs")) {
		const relPosix = toPosix(relative(ROOT, fullPath));
		if (isTestOnlySource(relPosix)) continue;
		const code = stripRustCommentsAndStrings(readFileSync(fullPath, "utf8"));
		const unportable = wasmUnportable(code);
		if (unportable) {
			report(
				relPosix,
				`WASM crate uses "${unportable}", which panics or is missing on wasm32-unknown-unknown. Use web_time for clocks and keep the engine single-threaded.`,
			);
		}
	}
}
