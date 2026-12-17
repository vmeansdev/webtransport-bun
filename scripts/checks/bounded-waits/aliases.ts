import ts from "typescript";
import type { WaitAlias } from "./config.ts";

export function unwrap(node: ts.Expression): ts.Expression {
	while (
		ts.isParenthesizedExpression(node) ||
		ts.isAsExpression(node) ||
		ts.isTypeAssertionExpression(node) ||
		ts.isNonNullExpression(node) ||
		ts.isSatisfiesExpression(node)
	)
		node = node.expression;
	return node;
}

export function memberName(node: ts.Expression): string | undefined {
	if (ts.isPropertyAccessExpression(node)) return node.name.text;
	if (ts.isElementAccessExpression(node)) {
		const key = unwrap(node.argumentExpression);
		if (ts.isStringLiteralLike(key)) return key.text;
	}
}

// Bind only when a possible alias or a stored next(ms) result needs lexical
// identity. Each embedded script is independent, with no lib or import loading.
export function bindings(source: ts.SourceFile) {
	let checker: ts.TypeChecker | undefined;
	const names = new Set<string>();
	const aliases = new Map<ts.Symbol, WaitAlias>();
	function symbol(id: ts.Identifier) {
		if (!checker) {
			const options = {
				noResolve: true,
				noLib: true,
				allowJs: true,
				types: [],
			};
			const host = ts.createCompilerHost(options);
			host.getSourceFile = () => source;
			checker = ts
				.createProgram([source.fileName], options, host)
				.getTypeChecker();
		}
		return checker.getSymbolAtLocation(id);
	}
	function register(id: ts.Identifier, alias: WaitAlias) {
		const key = symbol(id);
		if (key) {
			names.add(id.text);
			aliases.set(key, alias);
		}
	}
	function resolve(node: ts.Expression | undefined): WaitAlias | undefined {
		if (!node) return;
		const expr = unwrap(node);
		if (ts.isIdentifier(expr) && names.has(expr.text)) {
			const key = symbol(expr);
			return key && aliases.get(key);
		}
		const methodName = memberName(expr);
		if (methodName === "read" || methodName === "next") return { methodName };
		if (ts.isCallExpression(expr)) return bound(expr);
	}
	function bound(call: ts.CallExpression) {
		const callee = unwrap(call.expression);
		if (
			(ts.isPropertyAccessExpression(callee) ||
				ts.isElementAccessExpression(callee)) &&
			memberName(callee) === "bind"
		)
			return resolve(callee.expression);
	}
	function visit(node: ts.Node) {
		if (
			ts.isVariableDeclaration(node) &&
			ts.isObjectBindingPattern(node.name)
		) {
			for (const element of node.name.elements) {
				const key = element.propertyName ?? element.name;
				if (
					!ts.isIdentifier(element.name) ||
					!(ts.isIdentifier(key) || ts.isStringLiteralLike(key))
				)
					continue;
				if (key.text === "read" || key.text === "next")
					register(element.name, { methodName: key.text });
			}
		} else if (ts.isVariableDeclaration(node) && ts.isIdentifier(node.name)) {
			const alias = resolve(node.initializer);
			if (alias) register(node.name, alias);
		} else if (
			ts.isBinaryExpression(node) &&
			node.operatorToken.kind === ts.SyntaxKind.EqualsToken &&
			ts.isIdentifier(node.left)
		) {
			const alias = resolve(node.right);
			if (alias) register(node.left, alias);
		}
	}
	return { symbol, resolve, bound, visit };
}

export function enclosingStatement(node: ts.Node): ts.Node {
	let current = node;
	while (
		current.parent &&
		!ts.isBlock(current.parent) &&
		!ts.isSourceFile(current.parent) &&
		!ts.isCaseClause(current.parent) &&
		!ts.isDefaultClause(current.parent) &&
		!ts.isModuleBlock(current.parent)
	) {
		current = current.parent;
	}
	return current;
}
