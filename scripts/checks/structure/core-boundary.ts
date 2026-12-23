import { readFileSync } from "node:fs";
import { basename, relative, resolve } from "node:path";
import { isTestOnlySource, listFiles, toPosix } from "./files.ts";
import { report } from "./report.ts";
import { ROOT } from "./root.ts";
import { stripRustCommentsAndStrings } from "./rust-boundaries.ts";

// The generic core (docs/RFC_GENERIC_CORE.md) serves every language, so it
// knows none of them, and it leaves the process it runs in alone: its host
// supplies knobs and a report writer through process::configure.
// scripts/check-core-deps.ts checks what it links.
const FORBIDDEN: [RegExp, string][] = [
	[/\b(?:napi|napi_derive|uniffi)\b/, "names a language binding"],
	[/\benv::(?:var|vars|set_var|remove_var)(?:_os)?\b/, "uses the environment"],
	[
		/\b(?:stdout|stderr)\s*\(|\be?print(?:ln)?!/,
		"writes to the process's output",
	],
	[/\bprocess::(?:abort|exit)\b/, "ends the process"],
];

const TEST_ITEM = /#\[(?:cfg\(test\)|(?:tokio::)?test\b[^\]]*)\]/;

/** `code`, free of comments and strings, without its test-only items. */
function withoutTestItems(code: string): string {
	let out = "";
	let rest = code;
	for (;;) {
		const at = rest.search(TEST_ITEM);
		if (at < 0) return out + rest;
		out += rest.slice(0, at);
		let i = at;
		let depth = 0;
		for (; i < rest.length; i++) {
			const ch = rest[i] as string;
			if ("([{".includes(ch)) depth++;
			else if (")]}".includes(ch) && --depth === 0 && ch === "}") break;
			else if (ch === ";" && depth === 0) break;
		}
		rest = rest.slice(i + 1);
	}
}

export function checkCoreBoundary(): void {
	for (const path of listFiles(resolve(ROOT, "crates/core/src"), ".rs")) {
		const file = toPosix(relative(ROOT, path));
		if (isTestOnlySource(file) || basename(file) === "test_support.rs")
			continue;
		const code = withoutTestItems(
			stripRustCommentsAndStrings(readFileSync(path, "utf8")),
		);
		for (const [pattern, what] of FORBIDDEN) {
			const found = code.match(pattern)?.[0];
			if (found)
				report(
					file,
					`${what} (${found}). That belongs in an adapter such as crates/native; the core takes it from its host.`,
				);
		}
	}
}
