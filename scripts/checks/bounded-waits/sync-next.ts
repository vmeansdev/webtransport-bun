import ts from "typescript";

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

/**
 * `SinkReader.next(deadlineMs)` is a synchronous call bounded by its numeric
 * argument. A `.next(<arg>)` call is exempt only when nothing in its syntactic
 * context treats the result as a promise: not awaited, not returned from an
 * async function, not chained with then/catch/finally, not an argument to a
 * Promise combinator or to `expect(...).resolves/.rejects`. Holding the result
 * in a variable and awaiting it later is not tracked.
 */
export function isSyncBoundedNextCall(node: ts.CallExpression): boolean {
	if (
		!ts.isPropertyAccessExpression(node.expression) ||
		node.expression.name.text !== "next" ||
		node.arguments.length === 0
	) {
		return false;
	}
	let child: ts.Node = node;
	let parent: ts.Node | undefined = node.parent;
	while (
		parent &&
		(ts.isParenthesizedExpression(parent) ||
			ts.isAsExpression(parent) ||
			ts.isNonNullExpression(parent) ||
			ts.isSatisfiesExpression(parent))
	) {
		child = parent;
		parent = parent.parent;
	}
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
	if (ts.isPropertyAccessExpression(parent) && parent.expression === child) {
		return !["then", "catch", "finally"].includes(parent.name.text);
	}
	if (ts.isArrayLiteralExpression(parent) || ts.isSpreadElement(parent)) {
		return false;
	}
	if (
		ts.isCallExpression(parent) &&
		parent.arguments.includes(child as ts.Expression)
	) {
		const callee = parent.expression;
		if (
			ts.isPropertyAccessExpression(callee) &&
			ts.isIdentifier(callee.expression) &&
			callee.expression.text === "Promise" &&
			PROMISE_COMBINATORS.has(callee.name.text)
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
