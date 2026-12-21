import { execFileSync } from "node:child_process";
import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import ts from "typescript";
import { executionManifest, generatedEntrypoints } from "./test-execution.ts";

const root = resolve(import.meta.dir, "..");
const read = (path: string) => readFileSync(resolve(root, path), "utf8");
const rustTest = /^\s*#\[(?:tokio::)?test(?:\([^\]]*\))?\]/m;
export function suiteAlias(path: string) {
	if (path === "tools/interop/installed-browser-wasm.ts") return path;
	if (path.startsWith("vendor/") && path.endsWith(".rs")) {
		const src = read(path);
		if (
			rustTest.test(src) ||
			path.includes("/tests/") ||
			path.endsWith("_tests.rs") ||
			/#\[cfg\(test\)\][\s\S]*\bassert(?:_eq|_ne|_matches)?!/.test(src)
		)
			return path;
	}
	if (
		/\.test\.sh$|(?:^|\/)test-[^/]+\.sh$|\.test\.mjs$/.test(path) ||
		(path.endsWith(".mjs") && /["']node:test["']/.test(read(path)))
	)
		return path;
	if (path.startsWith("crates/") && path.endsWith(".rs")) {
		const src = read(path);
		// Some helpers are in test submodules, others are test-only functions
		// embedded in production modules without a test declaration.
		const helper =
			path.includes("_tests/") ||
			/#\[cfg\(test\)\]\s*(?:pub(?:\(\w+\))?\s+)?fn \w+_for_tests\b/.test(src);
		return rustTest.test(src) ||
			(helper && /\bassert(?:_eq|_ne|_matches)?!/.test(src))
			? path.replace(/^crates\/(\w+)\/src\//, "rs/$1/").slice(0, -3)
			: undefined;
	}
	if (
		/\.(test|spec|pw)\.ts$|\.test\.py$/.test(path) ||
		(path.startsWith("packages/webtransport/test/helpers/") &&
			path.endsWith(".ts") &&
			/\bexpect\s*\(/.test(read(path)))
	) {
		return path
			.replace(/^packages\/webtransport\/test\//, "")
			.replace(/\.test\.ts$/, "");
	}
}

export function checkRegister(
	markdown: string,
	suites: Map<string, string>,
	paths: Set<string>,
) {
	const requirements = new Map<
		string,
		{ source: string; rule: string; suites: string[] }
	>();
	const bySuite = new Map<string, string[]>();
	for (const line of markdown.split("\n")) {
		if (
			!line.startsWith("|") ||
			line.startsWith("| ID ") ||
			line.startsWith("|---")
		)
			continue;
		const fields = line.split("|").map((s) => s.trim());
		const [, id, source, rule, names] = fields;
		if (
			fields.length !== 6 ||
			!id ||
			!/^[A-Z][A-Z0-9-]+$/.test(id) ||
			!source ||
			!rule ||
			!names
		)
			throw Error(`Malformed contract ${line}`);
		if (requirements.has(id)) throw Error(`Duplicate ID ${id}`);
		if (!paths.has(`docs/${source}`)) throw Error(`Missing source ${source}`);
		const aliases = names.split(/\s+/);
		requirements.set(id, { source, rule, suites: aliases });
		for (const alias of aliases) {
			if (!suites.has(alias)) throw Error(`Unknown suite ${alias}`);
			const ids = bySuite.get(alias) ?? [];
			if (ids.includes(id)) throw Error(`Duplicate membership ${alias}`);
			ids.push(id);
			bySuite.set(alias, ids);
		}
	}
	for (const alias of suites.keys())
		if (!bySuite.has(alias)) throw Error(`Unmapped suite ${alias}`);
	checkReverse(requirements, bySuite);
	return { requirements, bySuite };
}
export function checkReverse(
	requirements: Map<string, { suites: string[] }>,
	bySuite: Map<string, string[]>,
) {
	for (const [id, requirement] of requirements)
		for (const alias of requirement.suites)
			if (!bySuite.get(alias)?.includes(id))
				throw Error(`Missing reverse membership ${alias} for ${id}`);
	for (const [alias, ids] of bySuite)
		for (const id of ids) {
			if (!requirements.get(id)?.suites.includes(alias))
				throw Error(`Unknown requirement or membership ${id}`);
		}
}

function registration(expression: ts.Expression): string | undefined {
	if (ts.isIdentifier(expression)) {
		if (expression.text === "describeCloseWaitsForFinAck") return "generator";
		if (expression.text === "expect" || expression.text === "expectTypeOf")
			return "assertion";
		if (expression.text === "test" || expression.text === "it") return "case";
	}
	if (
		ts.isCallExpression(expression) &&
		ts.isPropertyAccessExpression(expression.expression)
	) {
		const config = expression.expression;
		if (["skipIf", "if", "each"].includes(config.name.text))
			return registration(config.expression);
	}
	if (ts.isPropertyAccessExpression(expression)) {
		const kind = registration(expression.expression);
		if (
			kind === "case" &&
			["only", "skip", "todo", "concurrent", "serial"].includes(
				expression.name.text,
			)
		)
			return kind;
		if (kind === "assertion" && ["soft", "poll"].includes(expression.name.text))
			return kind;
	}
	return undefined;
}

export function sites(path: string, src = read(path)) {
	const result: { line: number; kind: string; label: string }[] = [];
	if (path.endsWith(".ts") || path.endsWith(".mjs")) {
		const file = ts.createSourceFile(path, src, ts.ScriptTarget.Latest, true);
		function walk(node: ts.Node) {
			if (ts.isCallExpression(node)) {
				const kind =
					path.endsWith(".mjs") &&
					ts.isPropertyAccessExpression(node.expression) &&
					node.expression.expression.getText(file) === "assert"
						? "assertion"
						: registration(node.expression);
				if (kind)
					result.push({
						line:
							file.getLineAndCharacterOfPosition(node.getStart(file)).line + 1,
						kind,
						label:
							node.arguments[0]?.getText(file).slice(0, 200) ??
							node.expression.getText(file),
					});
			}
			ts.forEachChild(node, walk);
		}
		walk(file);
	} else if (path.endsWith(".sh")) {
		for (const [i, line] of src.split("\n").entries()) {
			if (
				/^\s*(?:test\s|grep\s|reject\s|\[\[)|(?:\|\||&&|;)\s*exit 1\b/.test(
					line,
				)
			)
				result.push({
					line: i + 1,
					kind: "shell-candidate",
					label: line.trim(),
				});
		}
	} else {
		let pending = false;
		for (const [n, line] of src.split("\n").entries()) {
			if (/^\s*(?:\/\/|#(?!\[))/.test(line)) continue;
			if (rustTest.test(line)) pending = true;
			const name = path.endsWith(".rs")
				? pending
					? line.match(/\bfn\s+(\w+)/)
					: null
				: line.match(/\bdef\s+(test_\w+)/);
			if (name?.[1]) {
				result.push({ line: n + 1, kind: "case", label: name[1] });
				pending = false;
			}
			for (const match of line.matchAll(
				path.endsWith(".rs")
					? /\bassert(?:_eq|_ne|_matches)?!/g
					: /\b(?:self\.assert\w+|assert\b)/g,
			))
				result.push({
					line: n + 1,
					kind: "assertion",
					label: line.slice(match.index).trim().slice(0, 200),
				});
		}
	}
	return result;
}
export function inventory() {
	const paths = new Set(
		execFileSync("git", ["ls-files", "-z"], { cwd: root, encoding: "utf8" })
			.split("\0")
			.filter(Boolean),
	);
	const suites = new Map<string, string>();
	for (const path of paths) {
		const alias = suiteAlias(path);
		if (!alias) continue;
		if (suites.has(alias)) throw Error(`Ambiguous suite ${alias}`);
		suites.set(alias, path);
	}
	return { paths, suites };
}

// A watchdog or unrelated transport failure must not satisfy a rejection oracle.
// Inspect executable matcher calls, ignoring comments and fixture source strings.
export function checkRejections(path: string, source: string) {
	if (!source.includes("rejects")) return;
	const file = ts.createSourceFile(path, source, ts.ScriptTarget.Latest, true);
	function walk(node: ts.Node) {
		if (
			ts.isCallExpression(node) &&
			ts.isPropertyAccessExpression(node.expression)
		) {
			const matcher = node.expression;
			const chain = matcher.expression;
			if (
				ts.isPropertyAccessExpression(chain) &&
				chain.name.text === "rejects"
			) {
				const name = matcher.name.text;
				const argument = node.arguments[0]?.getText(file);
				if (
					["toBeDefined", "toBeTruthy"].includes(name) ||
					(["toThrow", "toThrowError"].includes(name) &&
						(!argument ||
							["Error", '""', "''", "/.*/", "/.+/"].includes(argument))) ||
					(name === "toBeInstanceOf" && argument === "Error")
				) {
					const line =
						file.getLineAndCharacterOfPosition(node.getStart(file)).line + 1;
					throw Error(
						`${path}:${line}: broad rejection matcher can accept a timeout; assert the intended failure`,
					);
				}
			}
		}
		ts.forEachChild(node, walk);
	}
	walk(file);
}
export function verify() {
	const { paths, suites } = inventory();
	for (const path of suites.values())
		if (path.endsWith(".ts")) checkRejections(path, read(path));
	return {
		...checkRegister(read("docs/TEST_CONTRACTS.md"), suites, paths),
		execution: executionManifest(suites),
		generated: generatedEntrypoints(suites),
		suites,
	};
}
if (import.meta.main) {
	const { requirements, bySuite, suites, execution, generated } = verify();
	if (process.argv.includes("--json")) {
		console.log(
			JSON.stringify(
				{
					requirements: Object.fromEntries(requirements),
					suites: Array.from(suites, ([alias, path]) => ({
						alias,
						path,
						requirements: bySuite.get(alias),
						execution: execution.get(alias),
						entrypoints: generated.get(alias),
						sites: sites(path),
					})),
				},
				null,
				2,
			),
		);
	} else
		console.log(`${requirements.size} requirements, ${suites.size} suites`);
}
