import ts from "typescript";
import { memberName, unwrap } from "./aliases.ts";

export const PROMISE_COMBINATORS = new Set([
	"all",
	"allSettled",
	"any",
	"race",
	"resolve",
]);

export function isAsyncFunction(node: ts.Node): boolean {
	return (
		ts.isFunctionLike(node) &&
		(ts.getCombinedModifierFlags(node as ts.Declaration) &
			ts.ModifierFlags.Async) !==
			0
	);
}

// These expressions can pass the actual result through to their parent.
// Conditions and the discarded left side of a comma do not do so.
function forwardsValue(parent: ts.Expression, child: ts.Expression): boolean {
	if (unwrap(parent) !== parent) return true;
	if (ts.isConditionalExpression(parent)) return parent.condition !== child;
	if (!ts.isBinaryExpression(parent)) return false;
	switch (parent.operatorToken.kind) {
		case ts.SyntaxKind.QuestionQuestionToken:
		case ts.SyntaxKind.BarBarToken:
			return true;
		case ts.SyntaxKind.AmpersandAmpersandToken:
		case ts.SyntaxKind.CommaToken:
			return parent.right === child;
		default:
			return false;
	}
}

/**
 * `SinkReader.next(deadlineMs)` is a synchronous call bounded by its numeric
 * argument. A `.next(<arg>)` call is exempt only when nothing in its syntactic
 * context treats the result as a promise: not awaited, not returned from an
 * async function, not chained with then/catch/finally, not an argument to a
 * Promise combinator or to `expect(...).resolves/.rejects`. Holding the result
 * in a local variable requires checking uses of that same binding.
 */
export function isSyncBoundedNextCall(
	node: ts.CallExpression,
	symbol: (id: ts.Identifier) => ts.Symbol | undefined,
): boolean {
	if (
		memberName(unwrap(node.expression)) !== "next" ||
		node.arguments.length === 0
	)
		return false;
	const seen = new Set<ts.Symbol>();
	function synchronousUses(id: ts.Identifier): boolean {
		const key = symbol(id);
		if (!key) return false;
		if (seen.has(key)) return true;
		seen.add(key);
		function asyncUse(ref: ts.Node): boolean {
			if (
				ts.isIdentifier(ref) &&
				ref !== id &&
				ref.text === id.text &&
				symbol(ref) === key
			) {
				return !synchronous(ref);
			}
			return ts.forEachChild(ref, asyncUse) ?? false;
		}
		return !asyncUse(node.getSourceFile());
	}
	function synchronous(value: ts.Expression): boolean {
		let child: ts.Expression = value;
		let parent: ts.Node = value.parent;
		while (ts.isExpression(parent) && forwardsValue(parent, child)) {
			child = parent;
			parent = parent.parent;
		}
		if (
			ts.isVariableDeclaration(parent) &&
			parent.initializer === child &&
			ts.isIdentifier(parent.name)
		)
			return synchronousUses(parent.name);
		if (
			ts.isBinaryExpression(parent) &&
			parent.right === child &&
			parent.operatorToken.kind === ts.SyntaxKind.EqualsToken &&
			ts.isIdentifier(parent.left)
		)
			return synchronousUses(parent.left) && synchronous(parent);
		if (!parent || ts.isAwaitExpression(parent)) {
			return false;
		}
		if (ts.isReturnStatement(parent)) {
			let fn: ts.Node | undefined = parent.parent;
			while (fn && !ts.isFunctionLike(fn)) {
				fn = fn.parent;
			}
			return !(fn && isAsyncFunction(fn));
		}
		if (ts.isArrowFunction(parent) && parent.body === child) {
			return !isAsyncFunction(parent);
		}
		if (
			(ts.isPropertyAccessExpression(parent) ||
				ts.isElementAccessExpression(parent)) &&
			parent.expression === child
		) {
			return !["then", "catch", "finally"].includes(memberName(parent) ?? "");
		}
		if (ts.isArrayLiteralExpression(parent) || ts.isSpreadElement(parent)) {
			return false;
		}
		if (ts.isCallExpression(parent) && parent.arguments.includes(child)) {
			const callee = unwrap(parent.expression);
			if (
				(ts.isPropertyAccessExpression(callee) ||
					ts.isElementAccessExpression(callee)) &&
				ts.isIdentifier(callee.expression) &&
				callee.expression.text === "Promise" &&
				PROMISE_COMBINATORS.has(memberName(callee) ?? "")
			) {
				return false;
			}
			if (ts.isIdentifier(callee) && callee.text === "expect") {
				const outer = parent.parent;
				if (
					ts.isPropertyAccessExpression(outer) &&
					(outer.name.text === "resolves" || outer.name.text === "rejects")
				) {
					return false;
				}
			}
		}
		return true;
	}
	return synchronous(node);
}
