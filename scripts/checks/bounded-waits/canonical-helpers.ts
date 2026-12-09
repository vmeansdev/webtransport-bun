import ts from "typescript";
import { CANONICAL_HELPERS, LOCAL_HELPER_NAMES } from "./config.ts";
import { isExampleCode, normalizeRelativePath } from "./paths.ts";

export function inferFunctionName(
	node: ts.SignatureDeclarationBase,
): string | null {
	if ("name" in node && node.name && ts.isIdentifier(node.name)) {
		return node.name.text;
	}

	const parent = node.parent;
	if (ts.isVariableDeclaration(parent) && ts.isIdentifier(parent.name)) {
		return parent.name.text;
	}
	if (ts.isPropertyAssignment(parent)) {
		if (ts.isIdentifier(parent.name) || ts.isStringLiteral(parent.name)) {
			return parent.name.text;
		}
	}
	if (ts.isMethodDeclaration(node) && ts.isIdentifier(node.name)) {
		return node.name.text;
	}

	return null;
}

export function enclosingFunctionName(node: ts.Node): string | null {
	let current: ts.Node | undefined = node.parent;
	while (current) {
		if (ts.isFunctionLike(current)) {
			return inferFunctionName(current);
		}
		current = current.parent;
	}
	return null;
}

export function isCanonicalHelper(
	filePath: string,
	functionName: string | null,
): boolean {
	if (!functionName) {
		return false;
	}
	const relativePath = normalizeRelativePath(filePath);
	// Example code defines its own helpers (it cannot import test helpers). As
	// with the allowlisted files, the function name is trusted, not inspected.
	if (isExampleCode(relativePath)) {
		return LOCAL_HELPER_NAMES.has(functionName);
	}
	const allowedFunctions = CANONICAL_HELPERS.get(relativePath);
	return allowedFunctions?.has(functionName) ?? false;
}
