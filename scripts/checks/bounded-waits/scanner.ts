import { readFileSync } from "node:fs";
import ts from "typescript";
import {
	enclosingStatement,
	maybeRegisterAlias,
	resolveRawMethodAlias,
} from "./aliases.ts";
import {
	enclosingFunctionName,
	isCanonicalHelper,
} from "./canonical-helpers.ts";
import {
	ANNOTATION_GRAMMAR,
	ANNOTATION_MARKER,
	MIN_REASON_WORDS,
	type Scope,
	type WaitHit,
} from "./config.ts";
import {
	isExampleCode,
	normalizeRelativePath,
	scriptKindFor,
} from "./paths.ts";
import { isSyncBoundedNextCall } from "./sync-next.ts";

export const annotatedSites = new Map<string, number>();

export function findRawWaits(filePath: string): WaitHit[] {
	const sourceText = readFileSync(filePath, "utf8");
	const sourceFile = ts.createSourceFile(
		filePath,
		sourceText,
		ts.ScriptTarget.Latest,
		true,
		scriptKindFor(filePath),
	);
	const hits: WaitHit[] = [];
	const sourceLines = sourceText.split(/\r?\n/);
	const usedAnnotationLines = new Set<number>();
	const scopeStack: Scope[] = [new Map()];

	function pushScope(): void {
		scopeStack.push(new Map());
	}

	function popScope(): void {
		scopeStack.pop();
	}

	function recordHit(
		node: ts.Node,
		kind: WaitHit["kind"],
		methodName?: "next" | "read",
	): void {
		const functionName = enclosingFunctionName(node);
		if (isCanonicalHelper(filePath, functionName)) {
			return;
		}
		const { line, character } = sourceFile.getLineAndCharacterOfPosition(
			node.getStart(),
		);
		const file = normalizeRelativePath(filePath);
		let hitKind = kind;
		if (isExampleCode(file)) {
			const statementLine = sourceFile.getLineAndCharacterOfPosition(
				enclosingStatement(node).getStart(),
			).line;
			const candidates = [statementLine, statementLine - 1].filter(
				(index) =>
					index >= 0 &&
					!usedAnnotationLines.has(index) &&
					// the line above must be a comment-only line
					(index === statementLine ||
						sourceLines[index]?.trimStart().startsWith("//")),
			);
			for (const index of candidates) {
				const text = sourceLines[index] ?? "";
				if (!ANNOTATION_MARKER.test(text)) {
					continue;
				}
				usedAnnotationLines.add(index);
				const reason = ANNOTATION_GRAMMAR.exec(text)?.[1]?.trim() ?? "";
				if (reason.split(/\s+/).filter(Boolean).length >= MIN_REASON_WORDS) {
					annotatedSites.set(file, (annotatedSites.get(file) ?? 0) + 1);
					return;
				}
				hitKind = "bad-annotation";
				break;
			}
		}
		hits.push({
			file,
			line: line + 1,
			column: character + 1,
			kind: hitKind,
			functionName,
			methodName,
		});
	}

	function visit(node: ts.Node): void {
		const createsScope =
			ts.isBlock(node) ||
			ts.isCaseBlock(node) ||
			ts.isCatchClause(node) ||
			ts.isFunctionLike(node);
		if (createsScope) {
			pushScope();
		}

		if (ts.isVariableDeclaration(node)) {
			maybeRegisterAlias(node, scopeStack);
		}
		if (ts.isBinaryExpression(node)) {
			maybeRegisterAlias(node, scopeStack);
		}

		if (ts.isCallExpression(node)) {
			const directMethod = resolveRawMethodAlias(node.expression, scopeStack);
			if (directMethod) {
				if (!isSyncBoundedNextCall(node)) {
					recordHit(
						node,
						ts.isIdentifier(node.expression) ? "alias" : "method",
						directMethod.methodName,
					);
				}
			} else if (
				ts.isPropertyAccessExpression(node.expression) &&
				node.expression.name.text === "bind"
			) {
				const boundMethod = resolveRawMethodAlias(
					node.expression.expression,
					scopeStack,
				);
				if (boundMethod) {
					recordHit(node, "bind", boundMethod.methodName);
				}
			}
		}
		if (ts.isForOfStatement(node) && node.awaitModifier) {
			recordHit(node, "for-await");
		}

		ts.forEachChild(node, visit);

		if (createsScope) {
			popScope();
		}
	}

	visit(sourceFile);
	return hits;
}
