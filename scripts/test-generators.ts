import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import ts from "typescript";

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
				if (!server) continue;
				let invoked = false;
				let filtered = name !== "blocked-write-cases";
				function visit(node: ts.Node) {
					if (
						ts.isBinaryExpression(node) &&
						node.operatorToken.kind === ts.SyntaxKind.EqualsEqualsEqualsToken &&
						node.left.getText(ast) === "c.server" &&
						ts.isStringLiteral(node.right) &&
						node.right.text === server
					)
						filtered = true;
					if (ts.isCallExpression(node) && ts.isIdentifier(node.expression)) {
						const arg = node.arguments[0];
						if (
							name === "fin-ack-suite" &&
							node.expression.text === "describeCloseWaitsForFinAck" &&
							arg &&
							ts.isStringLiteral(arg) &&
							arg.text === server
						)
							invoked = true;
						if (
							name === "blocked-write-cases" &&
							node.expression.text === "runCase" &&
							arg &&
							ts.isIdentifier(arg) &&
							arg.text === "c"
						)
							invoked = true;
					}
					ts.forEachChild(node, visit);
				}
				visit(ast);
				if (!invoked || !filtered) continue;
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
