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
	known: ReadonlySet<string>,
): string | null {
	if (!specifier.startsWith(".")) return null;
	const base = resolve(dirname(fromFile), specifier);
	// Resolve against the very same TS files used to construct the graph.
	// A missing target still needs path-based layering checks in partial trees.
	const direct = base.replace(/\.js$/, ".ts");
	const candidates = [direct, `${base}.ts`, resolve(base, "index.ts")];
	const target = candidates.find((candidate) => known.has(candidate)) ?? direct;
	const rel = toPosix(relative(srcRoot, target));
	return rel === ".." || rel.startsWith("../") ? null : rel;
}

// With verbatimModuleSyntax only statement-level `import type` and
// `export type ... from` are erased; inline `type` specifiers still emit the
// module request. Dynamic import() is deliberately not an edge.
function collectTsImports(
	srcRoot: string,
	filePath: string,
	known: ReadonlySet<string>,
): TsImportEdge[] {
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
		let request: ts.Expression | undefined;
		let isTypeOnly = false;
		if (ts.isImportDeclaration(node)) {
			request = node.moduleSpecifier;
			isTypeOnly = Boolean(node.importClause?.isTypeOnly);
		} else if (ts.isExportDeclaration(node)) {
			request = node.moduleSpecifier;
			isTypeOnly = node.isTypeOnly;
		} else if (
			ts.isImportEqualsDeclaration(node) &&
			ts.isExternalModuleReference(node.moduleReference)
		) {
			request = node.moduleReference.expression;
			isTypeOnly = node.isTypeOnly;
		}
		if (request && ts.isStringLiteral(request)) {
			const specifier = request.text;
			const targetRelFromSrc = resolveTsRelativeImport(
				srcRoot,
				filePath,
				specifier,
				known,
			);
			if (targetRelFromSrc)
				edges.push({ specifier, targetRelFromSrc, isTypeOnly });
		}
		ts.forEachChild(node, visit);
	};
	visit(sf);
	return edges;
}

// Both checks must inspect the same source snapshot. Parse each file once.
export function readTsImports(srcRoot: string) {
	const imports = new Map<string, TsImportEdge[]>();
	const known = new Set(listFiles(srcRoot, ".ts"));
	for (const file of known) {
		imports.set(file, collectTsImports(srcRoot, file, known));
	}
	return imports;
}
export type TsImports = ReturnType<typeof readTsImports>;
