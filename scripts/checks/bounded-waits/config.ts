import { resolve } from "node:path";

export const ROOT = resolve(
	process.env.CHECK_BOUNDED_WAITS_ROOT ?? resolve(import.meta.dir, "../../.."),
);
export const TARGETS = (
	process.env.CHECK_BOUNDED_WAITS_TARGETS?.split(":").filter(Boolean) ?? [
		"packages/webtransport/test",
		"tools/interop/tests",
		"tools/interop/tests-wasm",
		"tools/interop/addon-server.ts",
		"tools/interop/browser-helpers.ts",
		"tools/interop/run-iwa.mjs",
		"examples/webtransport-wasm-iwa/app.js",
	]
).map((target) => resolve(ROOT, target));
export const CANONICAL_HELPERS = new Map<string, Set<string>>([
	[
		"packages/webtransport/test/helpers/harness.ts",
		new Set(["readWithTimeout", "nextWithTimeout"]),
	],
	[
		"tools/interop/browser-helpers.ts",
		new Set(["readWithTimeout", "nextWithTimeout"]),
	],
]);

export const LOCAL_HELPER_NAMES = new Set([
	"readWithTimeout",
	"nextWithTimeout",
]);

export type WaitHit = {
	file: string;
	line: number;
	column: number;
	kind: "alias" | "bad-annotation" | "bind" | "for-await" | "method";
	functionName: string | null;
	methodName?: "next" | "read";
};

/**
 * Open-ended application loops (a demo server echoing for the life of a
 * session) cannot carry a per-read timeout. In example code only, a comment
 * `// bounded-wait: open-ended - <reason>` (hyphen or em dash, reason of at
 * least three words) on the line above the statement containing the wait, or
 * on the same line, exempts exactly that one wait. Test and tool code never
 * gets this exemption.
 */
export const ANNOTATION_MARKER = /\/\/\s*bounded-wait:/;
export const ANNOTATION_GRAMMAR =
	/\/\/\s*bounded-wait:\s*open-ended\s*[\u2014-]\s*(\S.*)$/;
export const MIN_REASON_WORDS = 3;

export type WaitAlias = {
	methodName: "next" | "read";
};

export type Scope = Map<string, WaitAlias>;
