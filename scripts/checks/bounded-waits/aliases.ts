import ts from "typescript";
import type { Scope, WaitAlias } from "./config.ts";

export function resolveRawMethodAlias(
	node: ts.Expression | undefined,
	scopeStack: Scope[],
): WaitAlias | null {
	if (!node) {
		return null;
	}
	if (ts.isIdentifier(node)) {
		for (let index = scopeStack.length - 1; index >= 0; index -= 1) {
			const alias = scopeStack[index]?.get(node.text);
			if (alias) {
				return alias;
			}
		}
		return null;
	}
	if (
		ts.isPropertyAccessExpression(node) &&
		(node.name.text === "read" || node.name.text === "next")
	) {
		return { methodName: node.name.text };
	}
	if (
		ts.isCallExpression(node) &&
		ts.isPropertyAccessExpression(node.expression) &&
		node.expression.name.text === "bind"
	) {
		return resolveRawMethodAlias(node.expression.expression, scopeStack);
	}
	return null;
}

export function registerBindingName(
	name: ts.BindingName,
	methodName: "next" | "read",
	scopeStack: Scope[],
): void {
	const scope = scopeStack.at(-1);
	if (!scope) {
		return;
	}
	if (ts.isIdentifier(name)) {
		scope.set(name.text, { methodName });
		return;
	}
	if (!ts.isObjectBindingPattern(name)) {
		return;
	}
	for (const element of name.elements) {
		if (!ts.isIdentifier(element.name)) {
			continue;
		}
		const propertyName =
			element.propertyName && ts.isIdentifier(element.propertyName)
				? element.propertyName.text
				: element.name.text;
		if (propertyName === methodName) {
			scope.set(element.name.text, { methodName });
		}
	}
}

export function maybeRegisterAlias(
	node: ts.VariableDeclaration | ts.BinaryExpression,
	scopeStack: Scope[],
): void {
	if (ts.isVariableDeclaration(node)) {
		if (ts.isObjectBindingPattern(node.name)) {
			for (const methodName of ["read", "next"] as const) {
				registerBindingName(node.name, methodName, scopeStack);
			}
		}
		const alias = resolveRawMethodAlias(node.initializer, scopeStack);
		if (!alias) {
			return;
		}
		registerBindingName(node.name, alias.methodName, scopeStack);
		return;
	}

	if (
		node.operatorToken.kind === ts.SyntaxKind.EqualsToken &&
		ts.isIdentifier(node.left)
	) {
		const alias = resolveRawMethodAlias(node.right, scopeStack);
		if (alias) {
			scopeStack.at(-1)?.set(node.left.text, alias);
		}
	}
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
