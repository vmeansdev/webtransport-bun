import {
	existsSync,
	mkdirSync,
	readdirSync,
	readFileSync,
	rmSync,
	writeFileSync,
} from "node:fs";
import { join, relative, resolve } from "node:path";
import ts from "typescript";
import { emitDeclarations } from "../../declarations-lib.ts";
import { unifiedDiff } from "./diff.ts";
import { normalizeDeclaration, reachableFiles } from "./normalize.ts";

export const REPORT_SUFFIX = ".d.ts.txt";

/** "." → root, "./wasm" → wasm, "./sink-reader" → sink-reader. */
export function reportName(exportKey: string): string {
	return exportKey === "." ? "root" : exportKey.replace(/^\.\//, "");
}

/** One normalized report per `exports` entry of the package at `packageDir`. */
export function buildReports(packageDir: string): Map<string, string> {
	const pkg = JSON.parse(
		readFileSync(join(packageDir, "package.json"), "utf8"),
	) as { exports?: Record<string, { types?: string }> };
	const tsconfig = join(packageDir, "tsconfig.build.json");
	const config = ts.readConfigFile(tsconfig, ts.sys.readFile);
	const outDir = resolve(
		packageDir,
		(config.config?.compilerOptions?.outDir as string | undefined) ?? "dist",
	);
	const files = emitDeclarations(tsconfig);
	const reports = new Map<string, string>();
	for (const [key, target] of Object.entries(pkg.exports ?? {})) {
		if (!target.types)
			throw new Error(`exports["${key}"] has no "types" condition`);
		const entry = relative(outDir, resolve(packageDir, target.types))
			.split("\\")
			.join("/");
		const body = reachableFiles(files, entry)
			.map(
				(file) =>
					`// ${file}\n${normalizeDeclaration(files.get(file) as string)}`,
			)
			.join("\n");
		reports.set(reportName(key), body);
	}
	return reports;
}

/** Diffs between committed reports and current ones; empty when they match. */
export function compareReports(
	reportDir: string,
	current: ReadonlyMap<string, string>,
): string[] {
	const diffs: string[] = [];
	const committed = existsSync(reportDir)
		? readdirSync(reportDir).filter((file) => file.endsWith(REPORT_SUFFIX))
		: [];
	for (const [name, text] of current) {
		const file = `${name}${REPORT_SUFFIX}`;
		const path = join(reportDir, file);
		const expected = existsSync(path)
			? readFileSync(path, "utf8").replace(/\r\n?/g, "\n")
			: "";
		const diff = unifiedDiff(expected, text, file);
		if (diff) diffs.push(diff);
	}
	for (const file of committed) {
		if (!current.has(file.slice(0, -REPORT_SUFFIX.length)))
			diffs.push(
				`docs/api-surface/${file}: no such entry point in package.json exports\n`,
			);
	}
	return diffs;
}

export function writeReports(
	reportDir: string,
	current: ReadonlyMap<string, string>,
): void {
	mkdirSync(reportDir, { recursive: true });
	for (const file of readdirSync(reportDir))
		if (
			file.endsWith(REPORT_SUFFIX) &&
			!current.has(file.slice(0, -REPORT_SUFFIX.length))
		)
			rmSync(join(reportDir, file));
	for (const [name, text] of current)
		writeFileSync(join(reportDir, `${name}${REPORT_SUFFIX}`), text);
}
