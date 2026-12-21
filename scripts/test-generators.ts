import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import ts from "typescript";

// Only these two generator families are approved. Compare whole parsed
// entry points, including imports and enclosing control flow. A matching
// call inside a dead function or an unrelated selector is insufficient.
const printer = ts.createPrinter({
	removeComments: true,
	newLine: ts.NewLineKind.LineFeed,
});
function registered(ast: ts.SourceFile, helper: string, server: string) {
	const source =
		helper === "fin-ack-suite"
			? `import { describeCloseWaitsForFinAck } from "../helpers/fin-ack-suite.js";
	describeCloseWaitsForFinAck("${server}");`
			: `import { describe, test } from "bun:test";
	import { caseName, cases, runCase } from "../helpers/blocked-write-cases.js";
	import { wasmAvailable } from "../helpers/wasm-availability.js";
	describe.skipIf(!wasmAvailable)(
		"a write blocked on flow control when its session ends",
		() => {
			for (const c of cases.filter((c) => c.server === "${server}"))
				test(caseName(c), () => runCase(c), 30_000);
		},
	);`;
	const contract = ts.createSourceFile(
		"registration.ts",
		source,
		ts.ScriptTarget.Latest,
		true,
	);
	return printer.printFile(ast) === printer.printFile(contract);
}

// Helpers are not matched by Bun's test-file glob. Require their actual
// registration sites for each server instead of treating the helper as a test.
export function generatedEntrypoints(
	suites: Map<string, string>,
	read = (path: string) =>
		readFileSync(resolve(import.meta.dir, "..", path), "utf8"),
) {
	const files = new Map<string, string[]>();
	for (const [alias, path] of suites) {
		if (!alias.startsWith("helpers/")) continue;
		const name = alias.slice("helpers/".length, -3);
		const calls: string[] = [];
		for (const [key, file] of suites) {
			if (
				!file.endsWith(".test.ts") ||
				!file.startsWith("packages/webtransport/test/")
			)
				continue;
			const src = read(file);
			if (!src.includes(name)) continue;
			const ast = ts.createSourceFile(file, src, ts.ScriptTarget.Latest, true);
			const imported = ast.statements.some(
				(statement) =>
					ts.isImportDeclaration(statement) &&
					ts.isStringLiteral(statement.moduleSpecifier) &&
					[`../helpers/${name}.js`, `../helpers/${name}.ts`].includes(
						statement.moduleSpecifier.text,
					) &&
					!statement.importClause?.isTypeOnly,
			);
			if (!imported) continue;
			if (name === "fin-ack-suite" || name === "blocked-write-cases") {
				const server = key.endsWith("-native-server")
					? "native"
					: key.endsWith("-wasm-server")
						? "wasm"
						: undefined;
				if (!server || !registered(ast, name, server)) continue;
			}
			calls.push(file);
		}
		if (!calls.length) throw Error(`No registered consumer of ${path}`);
		if (name === "fin-ack-suite" || name === "blocked-write-cases")
			for (const engine of ["native", "wasm"])
				if (!calls.some((file) => file.endsWith(`-${engine}-server.test.ts`)))
					throw Error(`Missing ${engine} generator for ${alias}`);
		files.set(alias, calls);
	}
	return files;
}
