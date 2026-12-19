import { existsSync, readdirSync, readFileSync } from "node:fs";
import { relative, resolve, sep } from "node:path";

export const rootOverride =
	process.env.CHECK_RUST_LINTS_ROOT_UNSAFE_TEST_SEAM === "1"
		? process.env.CHECK_RUST_LINTS_ROOT
		: undefined;
export const ROOT = resolve(
	rootOverride ?? resolve(import.meta.dir, "../../.."),
);
export const POLICY_PATH = "docs/rust-lints/policy.json";
export const UPDATE_COMMAND = "bun scripts/check-rust-lints.ts --update";

export type LintTable = Record<string, Record<string, unknown>>;
export type Policy = {
	comment: string;
	manifests: Record<string, unknown>;
	clippyToml: Record<string, unknown>;
	parityExceptions: Record<string, Record<string, string>>;
	ignoredTests: Record<string, string>;
	insecureFeatures: Record<string, Record<string, string>>;
	forbidUnsafeCode: string[];
};

export type Violation = { location: string; message: string };
export const violations: Violation[] = [];
export function report(location: string, message: string): void {
	violations.push({ location, message });
}

export function read(rel: string): string {
	return readFileSync(resolve(ROOT, rel), "utf8").replace(/\r\n/g, "\n");
}

export function exists(rel: string): boolean {
	return existsSync(resolve(ROOT, rel));
}

export function readPolicy(): Policy {
	return JSON.parse(read(POLICY_PATH)) as Policy;
}

// Third-party code (vendor/), build output and local scratch are not ours.
const SKIP = new Set([
	"node_modules",
	"target",
	"vendor",
	"pkg",
	"dist",
	"wasm-dist",
	"corpora",
	"artifacts",
]);

// Dot entries that configure lints. Clippy reads .clippy.toml as readily as
// clippy.toml, so both are seen at every depth; .git and every other dot
// entry stay unwalked.
const LINT_DOT_ENTRIES = new Set([".cargo", ".clippy.toml"]);

function walk(dir: string, out: string[]): void {
	for (const entry of readdirSync(dir, { withFileTypes: true })) {
		if (entry.name.startsWith(".") && !LINT_DOT_ENTRIES.has(entry.name))
			continue;
		if (SKIP.has(entry.name) || entry.name.startsWith("target-")) continue;
		const full = resolve(dir, entry.name);
		if (entry.isDirectory()) walk(full, out);
		else if (entry.isFile())
			out.push(relative(ROOT, full).split(sep).join("/"));
	}
}

let cached: string[] | undefined;
/** Every first-party file path, posix and relative to ROOT. */
export function firstPartyFiles(): string[] {
	if (!cached) {
		cached = [];
		walk(ROOT, cached);
		cached.sort();
	}
	return cached;
}

export function canonical(value: unknown): string {
	return JSON.stringify(value, (_key, v) =>
		v && typeof v === "object" && !Array.isArray(v)
			? Object.fromEntries(
					Object.entries(v as Record<string, unknown>).sort(([a], [b]) =>
						a < b ? -1 : a > b ? 1 : 0,
					),
				)
			: v,
	);
}
