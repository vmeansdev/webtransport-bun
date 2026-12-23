import { dirname } from "node:path";
import {
	canonical,
	firstPartyFiles,
	type LintTable,
	POLICY_PATH,
	type Policy,
	read,
	report,
	UPDATE_COMMAND,
} from "./context.ts";

// Every lint the shared table adopts. Dropping one needs a change to this
// checker, where review sees it, not only to a manifest and its snapshot.
const GUIDE_FLOOR: Record<string, string[]> = {
	rust: [
		"unsafe_code",
		"unsafe_op_in_unsafe_fn",
		"unused_must_use",
		"unreachable_pub",
		"unexpected_cfgs",
	],
	clippy: [
		"all",
		"allow_attributes",
		"allow_attributes_without_reason",
		"undocumented_unsafe_blocks",
		"multiple_unsafe_ops_per_block",
		"unwrap_used",
		"expect_used",
		"panic",
		"todo",
		"unimplemented",
		"dbg_macro",
		"print_stdout",
		"print_stderr",
		"await_holding_lock",
		"await_holding_refcell_ref",
		"let_underscore_future",
		"unused_async",
		"or_fun_call",
		"large_futures",
		"large_enum_variant",
		"large_stack_frames",
		"mem_forget",
		"exit",
	],
};
// Floor lints a standalone crate may leave out. policy.json gives the
// reason; an exception listed only there is not honored.
const FLOOR_EXCEPTIONS: Record<string, string[]> = {
	"crates/wasm/Cargo.toml": ["rust.unreachable_pub"],
};
const RANK: Record<string, number> = { allow: 0, warn: 1, deny: 2, forbid: 3 };
const DENY = 2;

type Toml = Record<string, unknown>;
const parse = (rel: string) => Bun.TOML.parse(read(rel)) as Toml;
const obj = (v: unknown) =>
	v && typeof v === "object" ? (v as Record<string, unknown>) : undefined;

function level(entry: unknown): string | undefined {
	if (typeof entry === "string") return entry;
	const level = obj(entry)?.level;
	return typeof level === "string" ? level : undefined;
}

export function manifestPaths(): string[] {
	return firstPartyFiles().filter(
		(p) => p === "Cargo.toml" || p.endsWith("/Cargo.toml"),
	);
}

/** The lint view of a manifest that the snapshot pins. */
export function lintView(rel: string): Record<string, unknown> {
	const toml = parse(rel);
	if (rel === "Cargo.toml")
		return { "workspace.lints": obj(obj(toml.workspace)?.lints) ?? null };
	return { lints: obj(toml.lints) ?? null };
}

export function sharedTable(): LintTable {
	return (obj(obj(parse("Cargo.toml").workspace)?.lints) ?? {}) as LintTable;
}

function members(): Set<string> {
	const list = obj(parse("Cargo.toml").workspace)?.members;
	return new Set(
		(Array.isArray(list) ? list : []).map((m) => `${String(m)}/Cargo.toml`),
	);
}

function checkFloor(shared: LintTable): void {
	for (const [tool, names] of Object.entries(GUIDE_FLOOR))
		for (const name of names)
			if (!(name in (shared[tool] ?? {})))
				report(
					"Cargo.toml",
					`[workspace.lints.${tool}] must set ${name}; it is part of the guide's floor`,
				);
	for (const [tool, table] of Object.entries(shared))
		for (const [name, entry] of Object.entries(table))
			if ((RANK[level(entry) ?? ""] ?? -1) < DENY)
				report(
					"Cargo.toml",
					`[workspace.lints.${tool}] ${name} is ${JSON.stringify(level(entry))}; the shared table only denies or forbids`,
				);
}

function isFloor(key: string): boolean {
	const [tool = "", name = ""] = key.split(".");
	return (GUIDE_FLOOR[tool] ?? []).includes(name);
}

function checkOptIn(rel: string, shared: LintTable, policy: Policy): void {
	const toml = parse(rel);
	const lints = obj(toml.lints);
	if (members().has(rel)) {
		if (lints?.workspace !== true || Object.keys(lints).length !== 1)
			report(
				rel,
				"must opt into the shared lint table with exactly `[lints] workspace = true`",
			);
		return;
	}
	if (!lints || lints.workspace !== undefined) {
		report(
			rel,
			"is not a root workspace member, so it needs its own [lints] table at parity with [workspace.lints]",
		);
		return;
	}
	const exceptions = policy.parityExceptions[rel] ?? {};
	const reviewed = (key: string) =>
		key in exceptions &&
		(!isFloor(key) || (FLOOR_EXCEPTIONS[rel] ?? []).includes(key));
	for (const key of Object.keys(exceptions))
		if (!reviewed(key))
			report(
				POLICY_PATH,
				`parityExceptions lets ${rel} drop ${key}, a floor lint; only the exceptions in scripts/checks/rust-lints/manifests.ts are honored`,
			);
	for (const [tool, table] of Object.entries(shared))
		for (const [name, entry] of Object.entries(table)) {
			if (reviewed(`${tool}.${name}`)) continue;
			const own = level(obj(lints[tool])?.[name]);
			if ((RANK[own ?? ""] ?? -1) < (RANK[level(entry) ?? ""] ?? 0))
				report(
					rel,
					`[lints.${tool}] ${name} is ${own === undefined ? "missing" : JSON.stringify(own)}; parity with [workspace.lints] needs ${JSON.stringify(level(entry))} or stronger`,
				);
		}
}

export function checkManifests(policy: Policy): number {
	const paths = manifestPaths();
	const shared = sharedTable();
	checkFloor(shared);
	for (const rel of paths) {
		const pinned = policy.manifests[rel];
		if (pinned === undefined) {
			report(
				rel,
				`first-party manifest is missing from ${POLICY_PATH}; review its lint table and run ${UPDATE_COMMAND}`,
			);
			continue;
		}
		if (canonical(lintView(rel)) !== canonical(pinned))
			report(
				rel,
				`lint table differs from the reviewed snapshot in ${POLICY_PATH}. If the change is intended, run ${UPDATE_COMMAND} and commit the snapshot with it`,
			);
		if (rel !== "Cargo.toml") checkOptIn(rel, shared, policy);
	}
	for (const rel of Object.keys(policy.manifests))
		if (!paths.includes(rel))
			report(
				POLICY_PATH,
				`pins ${rel}, which no longer exists; run ${UPDATE_COMMAND}`,
			);
	return paths.length;
}

export function checkClippyConfig(policy: Policy): void {
	const crateDirs = manifestPaths().map((p) => dirname(p));
	for (const rel of firstPartyFiles()) {
		const name = rel.split("/").pop() ?? "";
		if (rel === "clippy.toml") {
			if (canonical(Bun.TOML.parse(read(rel))) !== canonical(policy.clippyToml))
				report(
					rel,
					`differs from the reviewed snapshot in ${POLICY_PATH}. If the change is intended, run ${UPDATE_COMMAND} and commit the snapshot with it`,
				);
		} else if (
			(name === "clippy.toml" || name === ".clippy.toml") &&
			crateDirs.some((d) => d === "." || rel.startsWith(`${d}/`))
		) {
			report(
				rel,
				"only the root clippy.toml may configure clippy; a nested one replaces it for that crate",
			);
		}
	}
}

export function updatedManifests(): Record<string, unknown> {
	return Object.fromEntries(manifestPaths().map((p) => [p, lintView(p)]));
}
