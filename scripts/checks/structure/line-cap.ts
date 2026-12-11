import { readFileSync } from "node:fs";
import { relative, resolve } from "node:path";
import { DEFAULT_MAX_LINES, SOURCE_ROOTS } from "./config.ts";
import { isTestOnlySource, listFiles, toPosix } from "./files.ts";
import { report } from "./report.ts";
import { ROOT } from "./root.ts";

export function countLines(text: string): number {
	const newlines = text.split("\n").length - 1;
	return text.length > 0 && !text.endsWith("\n") ? newlines + 1 : newlines;
}

export function checkFileSizes(): void {
	for (const { dir, ext } of SOURCE_ROOTS) {
		const rootDir = resolve(ROOT, dir);
		for (const fullPath of listFiles(rootDir, ext)) {
			const relPosix = toPosix(relative(ROOT, fullPath));
			if (isTestOnlySource(relPosix)) continue;
			const text = readFileSync(fullPath, "utf8");
			const lineCount = countLines(text);
			if (lineCount > DEFAULT_MAX_LINES) {
				report(
					relPosix,
					`has ${lineCount} lines (max ${DEFAULT_MAX_LINES}). Extract focused submodules so each file stays readable and easy for agents to navigate.`,
				);
			}
		}
	}
}
