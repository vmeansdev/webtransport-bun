import { readFileSync } from "node:fs";
import { dirname, relative, resolve } from "node:path";
import ts from "typescript";
import { listFiles, toPosix } from "./files.ts";

export type TsImportEdge = {
	specifier: string;
	targetRelFromSrc: string;
	isTypeOnly: boolean;
};

function resolveTsRelativeImport(
	srcRoot: string,
	fromFile: string,
	specifier: string,
): string | null {
	if (!specifier.startsWith(".")) return null;
	const base = resolve(dirname(fromFile), specifier);
	const candidates = [
		base.replace(/\.js$/, ".ts"),
		`${base}.ts`,
		resolve(base, "index.ts"),
	];
	for (const candidate of candidates) {
		const rel = toPosix(relative(srcRoot, candidate));
		if (!rel.startsWith("..")) return rel;
	}
	return null;
}

// With verbatimModuleSyntax only statement-level `import type` and
// `export type ... from` are erased; inline `type` specifiers still emit the
// module request. Dynamic import() is deliberately not an edge.
function collectTsImports(srcRoot: string, filePath: string): TsImportEdge[] {
	const text = readFileSync(filePath, "utf8");
	const sf = ts.createSourceFile(
		filePath,
		text,
		ts.ScriptTarget.Latest,
		true,
		ts.ScriptKind.TS,
	);
	const edges: TsImportEdge[] = [];
	const visit = (node: ts.Node) => {
		if (
			ts.isImportDeclaration(node) &&
			ts.isStringLiteral(node.moduleSpecifier)
		) {
			const spec = node.moduleSpecifier.text;
			const target = resolveTsRelativeImport(srcRoot, filePath, spec);
			if (target) {
				const clause = node.importClause;
				edges.push({
					specifier: spec,
					targetRelFromSrc: target,
					isTypeOnly: Boolean(clause?.isTypeOnly),
				});
			}
		} else if (
			ts.isExportDeclaration(node) &&
			node.moduleSpecifier &&
			ts.isStringLiteral(node.moduleSpecifier)
		) {
			const spec = node.moduleSpecifier.text;
			const target = resolveTsRelativeImport(srcRoot, filePath, spec);
			if (target) {
				edges.push({
					specifier: spec,
					targetRelFromSrc: target,
					isTypeOnly: Boolean(node.isTypeOnly),
				});
			}
		}
		ts.forEachChild(node, visit);
	};
	visit(sf);
	return edges;
}

// Both checks must inspect the same source snapshot. Parse each file once.
export function readTsImports(srcRoot: string) {
	const imports = new Map<string, TsImportEdge[]>();
	for (const file of listFiles(srcRoot, ".ts")) {
		imports.set(file, collectTsImports(srcRoot, file));
	}
	return imports;
}
export type TsImports = ReturnType<typeof readTsImports>;
