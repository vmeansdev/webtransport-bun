import { existsSync, readdirSync } from "node:fs";
import { relative, resolve, sep } from "node:path";
import ts from "typescript";
import { ROOT } from "./config.ts";

export function isExampleCode(relativePath: string): boolean {
	return relativePath.startsWith("examples/") && !/\.test\./.test(relativePath);
}

export function normalizeRelativePath(filePath: string): string {
	return relative(ROOT, filePath).split(sep).join("/");
}

export function listTargetFiles(targetPath: string): string[] {
	if (!existsSync(targetPath)) {
		return [];
	}
	try {
		const entries = readdirSync(targetPath, { withFileTypes: true });
		const files: string[] = [];
		for (const entry of entries) {
			const fullPath = resolve(targetPath, entry.name);
			if (entry.isDirectory()) {
				files.push(...listTargetFiles(fullPath));
				continue;
			}
			if (
				entry.isFile() &&
				(entry.name.endsWith(".ts") ||
					entry.name.endsWith(".js") ||
					entry.name.endsWith(".mjs"))
			) {
				files.push(fullPath);
			}
		}
		return files;
	} catch (error) {
		if ((error as NodeJS.ErrnoException).code === "ENOTDIR") {
			return targetPath.endsWith(".ts") ||
				targetPath.endsWith(".js") ||
				targetPath.endsWith(".mjs")
				? [targetPath]
				: [];
		}
		throw error;
	}
}

export function scriptKindFor(filePath: string): ts.ScriptKind {
	if (filePath.endsWith(".js")) {
		return ts.ScriptKind.JS;
	}
	if (filePath.endsWith(".mjs")) {
		return ts.ScriptKind.JS;
	}
	return ts.ScriptKind.TS;
}
