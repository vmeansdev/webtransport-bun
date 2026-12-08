import { existsSync, readdirSync } from "node:fs";
import { basename, resolve, sep } from "node:path";
import { ROOT } from "./root.ts";

export function toPosix(path: string): string {
	return path.split(sep).join("/");
}

export function listFiles(dir: string, ext: string): string[] {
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

export function isTestOnlySource(relPosix: string): boolean {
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
