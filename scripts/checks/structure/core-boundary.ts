import { existsSync, readFileSync } from "node:fs";
import { relative, resolve } from "node:path";
import { isTestOnlySource, listFiles, toPosix } from "./files.ts";
import { report } from "./report.ts";
import { ROOT, rootOverride } from "./root.ts";
import { stripRustCommentsAndStrings } from "./rust-boundaries.ts";

export const NAPI_FILES_LIST = "scripts/checks/structure/napi-files.json";

// The generic core (docs/RFC_GENERIC_CORE.md) must not know about N-API. Until
// it is a crate of its own, this list holds every production file that still
// references napi. It only shrinks: a new file fails, and so does a listed file
// that no longer needs its entry.
export function checkCoreBoundary(): void {
	const listPath = resolve(ROOT, NAPI_FILES_LIST);
	if (!existsSync(listPath)) {
		// Fixture trees in the gate's own tests do not all carry the list.
		if (rootOverride === undefined) report(NAPI_FILES_LIST, "is missing");
		return;
	}
	const allowed = new Set(
		JSON.parse(readFileSync(listPath, "utf8")) as string[],
	);
	for (const path of listFiles(resolve(ROOT, "crates/native/src"), ".rs")) {
		const file = toPosix(relative(ROOT, path));
		if (isTestOnlySource(file)) continue;
		const code = stripRustCommentsAndStrings(readFileSync(path, "utf8"));
		if (!/\bnapi(?:_derive)?\b/.test(code)) continue;
		if (!allowed.delete(file)) {
			report(
				file,
				`references napi but is not in ${NAPI_FILES_LIST}. Keep N-API types in the adapter files; the core returns its own types.`,
			);
		}
	}
	for (const file of allowed) {
		report(
			file,
			`no longer references napi (or is gone). Remove it from ${NAPI_FILES_LIST}.`,
		);
	}
}
