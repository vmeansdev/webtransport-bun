#!/usr/bin/env bun
/**
 * Declaration snapshot gate. Emits the package's `.d.ts` files in memory,
 * takes the files reachable from each `exports` entry point, normalizes them
 * and compares the result with the committed reports in docs/api-surface/.
 * Any difference in an exported type, an option, a signature or an
 * `@experimental` / `@deprecated` / `@internal` tag fails the check.
 *
 *   bun scripts/check-api-surface.ts           check
 *   bun scripts/check-api-surface.ts --update  accept the current surface
 */

import {
	existsSync,
	mkdirSync,
	readdirSync,
	readFileSync,
	rmSync,
	writeFileSync,
} from "node:fs";
import { dirname, join, posix, relative, resolve } from "node:path";
import ts from "typescript";
import { emitDeclarations } from "./declarations-lib.ts";

const KEPT_TAGS = ["@experimental", "@deprecated", "@internal"] as const;
const REPORT_SUFFIX = ".d.ts.txt";
export const UPDATE_COMMAND = "bun scripts/check-api-surface.ts --update";

/**
 * Drop comments except for the stability tags, then whitespace noise: line
 * endings, trailing spaces and blank lines. Indentation is kept so the report
 * reads like the declarations it came from.
 */
export function normalizeDeclaration(text: string): string {
	const source = text.replace(/\r\n?/g, "\n");
	const scanner = ts.createScanner(
		ts.ScriptTarget.Latest,
		false,
		ts.LanguageVariant.Standard,
		source,
	);
	let out = "";
	let last = 0;
	for (
		let token = scanner.scan();
		token !== ts.SyntaxKind.EndOfFileToken;
		token = scanner.scan()
	) {
		if (
			token !== ts.SyntaxKind.SingleLineCommentTrivia &&
			token !== ts.SyntaxKind.MultiLineCommentTrivia
		)
			continue;
		const start = scanner.getTokenStart();
		const comment = scanner.getTokenText();
		out += source.slice(last, start);
		const tags = KEPT_TAGS.filter((tag) =>
			new RegExp(`${tag}(?![\\w-])`).test(comment),
		);
		if (tags.length > 0) out += `/** ${tags.join(" ")} */`;
		else out = out.replace(/[ \t]+$/, "");
		last = scanner.getTokenEnd();
	}
	out += source.slice(last);
	return `${out
		.split("\n")
		.map((line) => line.trimEnd())
		.filter((line) => line.trim() !== "")
		.join("\n")}\n`;
}

const RELATIVE_SPECIFIER =
	/(?:\bfrom\s*|\bimport\s*\(\s*|^\s*import\s+)["'](\.{1,2}\/[^"']+)["']/gm;

/** The emitted file a relative specifier in `fromFile` refers to. */
function resolveSpecifier(fromFile: string, specifier: string): string {
	const target = posix.normalize(
		posix.join(posix.dirname(fromFile), specifier),
	);
	return target.replace(/\.(?:js|ts|mjs|cjs)$/, "").concat(".d.ts");
}

/** `entry` and every emitted file it reaches, entry first, the rest sorted. */
export function reachableFiles(
	files: ReadonlyMap<string, string>,
	entry: string,
): string[] {
	const seen = new Set<string>();
	const queue = [entry];
	while (queue.length > 0) {
		const file = queue.shift() as string;
		if (seen.has(file)) continue;
		const text = files.get(file);
		if (text === undefined)
			throw new Error(`declaration ${file} was not emitted`);
		seen.add(file);
		for (const match of text.matchAll(RELATIVE_SPECIFIER))
			queue.push(resolveSpecifier(file, match[1] as string));
	}
	const rest = [...seen]
		.filter((file) => file !== entry)
		.sort((a, b) => (a < b ? -1 : a > b ? 1 : 0));
	return [entry, ...rest];
}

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

/** Minimal unified diff (3 lines of context) of two texts, `""` when equal. */
export function unifiedDiff(
	expected: string,
	actual: string,
	label: string,
): string {
	if (expected === actual) return "";
	const a = expected.replace(/\n$/, "").split("\n");
	const b = actual.replace(/\n$/, "").split("\n");
	const lcs: Uint32Array[] = Array.from(
		{ length: a.length + 1 },
		() => new Uint32Array(b.length + 1),
	);
	for (let i = a.length - 1; i >= 0; i--)
		for (let j = b.length - 1; j >= 0; j--)
			(lcs[i] as Uint32Array)[j] =
				a[i] === b[j]
					? ((lcs[i + 1] as Uint32Array)[j + 1] as number) + 1
					: Math.max(
							(lcs[i + 1] as Uint32Array)[j] as number,
							(lcs[i] as Uint32Array)[j + 1] as number,
						);
	type Op = { kind: " " | "-" | "+"; text: string; ai: number; bi: number };
	const ops: Op[] = [];
	let i = 0;
	let j = 0;
	while (i < a.length || j < b.length) {
		if (i < a.length && j < b.length && a[i] === b[j]) {
			ops.push({ kind: " ", text: a[i] as string, ai: i++, bi: j++ });
		} else if (
			j < b.length &&
			(i >= a.length ||
				((lcs[i] as Uint32Array)[j + 1] as number) >
					((lcs[i + 1] as Uint32Array)[j] as number))
		) {
			ops.push({ kind: "+", text: b[j] as string, ai: i, bi: j++ });
		} else {
			ops.push({ kind: "-", text: a[i] as string, ai: i++, bi: j });
		}
	}
	const context = 3;
	const changed = ops.flatMap((op, index) => (op.kind === " " ? [] : [index]));
	const lines = [`--- docs/api-surface/${label}`, `+++ ${label} (current)`];
	let c = 0;
	while (c < changed.length) {
		let last = c;
		while (
			last + 1 < changed.length &&
			(changed[last + 1] as number) - (changed[last] as number) <=
				2 * context + 1
		)
			last++;
		const hunk = ops.slice(
			Math.max(0, (changed[c] as number) - context),
			Math.min(ops.length, (changed[last] as number) + context + 1),
		);
		const first = hunk[0] as Op;
		const aLen = hunk.filter((op) => op.kind !== "+").length;
		const bLen = hunk.filter((op) => op.kind !== "-").length;
		lines.push(
			`@@ -${first.ai + 1},${aLen} +${first.bi + 1},${bLen} @@`,
			...hunk.map((op) => `${op.kind}${op.text}`),
		);
		c = last + 1;
	}
	return `${lines.join("\n")}\n`;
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

if (import.meta.main) {
	const root = resolve(dirname(Bun.fileURLToPath(import.meta.url)), "..");
	const packageDir = join(root, "packages", "webtransport");
	const reportDir = join(root, "docs", "api-surface");
	const current = buildReports(packageDir);
	if (process.argv.includes("--update")) {
		writeReports(reportDir, current);
		console.log(
			`api surface: wrote ${current.size} reports to docs/api-surface/`,
		);
	} else {
		const diffs = compareReports(reportDir, current);
		if (diffs.length > 0) {
			process.stdout.write(diffs.join("\n"));
			console.error(
				`\napi surface: the public declarations changed. If the change is intended, accept it with:\n  ${UPDATE_COMMAND}\nand commit docs/api-surface/ with it.`,
			);
			process.exit(1);
		}
		console.log(
			`api surface: ${current.size} entry points match docs/api-surface/`,
		);
	}
}
