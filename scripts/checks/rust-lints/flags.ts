import { readdirSync } from "node:fs";
import { resolve } from "node:path";
import { exists, firstPartyFiles, ROOT, read, report } from "./context.ts";

// rustc flags that lower a lint level, also glued to the lint name as in
// -Awarnings: -A, -W, --allow, --warn, --force-warn and --cap-lints.
// -Wl, is a linker flag, not a lint level.
// Cargo separates encoded arguments with ASCII unit separators. Shell
// scripts may also spell that separator as an escape before evaluation.
const LINT_LOWERING = {
	test(value: string): boolean {
		return /(?:^|\\x1[fF]|\\u001[fF]|\\037|[\s"'=,[])(?:-A|-W(?!l,)|--allow|--warn|--force-warn|--cap-lints)/.test(
			value.replaceAll("\x1f", " "),
		);
	},
};
// Where those flags reach rustc or clippy from outside the lint tables.
const FLAG_CARRIER =
	/RUSTFLAGS|cargo\s+(?:\+\S+\s+)?clippy|clippy-driver|\brustc\s/;
// Points clippy at a config other than the reviewed root clippy.toml.
const CONF_DIR = "CLIPPY_CONF_DIR";

const LOWERED =
	"lowers a lint level through rustc flags; change the reviewed lint table instead";
const REDIRECTED = `sets ${CONF_DIR}, which replaces the reviewed root clippy.toml`;

const WRAPPER =
	/\b(?:(?:CARGO_BUILD_)?RUSTC_WORKSPACE_WRAPPER|rustc-workspace-wrapper)\b/;
const WRAPPED =
	"sets a workspace rustc wrapper outside the reviewed lint policy";

function checkLine(where: string, line: string): void {
	if (line.trim().startsWith("#")) return;
	if (WRAPPER.test(line)) report(where, WRAPPED);
	if (line.includes(CONF_DIR)) report(where, REDIRECTED);
	else if (FLAG_CARRIER.test(line) && LINT_LOWERING.test(line))
		report(where, LOWERED);
}

function checkLines(file: string, text: string): void {
	text.split("\n").forEach((line, i) => {
		checkLine(`${file}:${i + 1}`, line);
	});
}

// Walks a parsed workflow: env maps at every level and every run script.
function checkWorkflowNode(file: string, node: unknown): void {
	if (Array.isArray(node)) {
		for (const item of node) checkWorkflowNode(file, item);
		return;
	}
	if (!node || typeof node !== "object") return;
	for (const [key, value] of Object.entries(node)) {
		if (WRAPPER.test(key)) report(file, WRAPPED);
		if (key === CONF_DIR) report(`${file} (${key})`, REDIRECTED);
		else if (/RUSTFLAGS$/.test(key) && LINT_LOWERING.test(String(value)))
			report(`${file} (${key})`, LOWERED);
		else if (key === "run" && typeof value === "string")
			checkLines(file, value);
		else checkWorkflowNode(file, value);
	}
}

function yamlFiles(dir: string): string[] {
	if (!exists(dir)) return [];
	return (readdirSync(resolve(ROOT, dir), { recursive: true }) as string[])
		.map((p) => `${dir}/${p.split("\\").join("/")}`)
		.filter((p) => /\.ya?ml$/.test(p));
}

/**
 * No lint level may be lowered outside the lint tables: not by rustflags in
 * a cargo config, not by RUSTFLAGS or clippy arguments in CI, package
 * scripts or shell scripts, and clippy may not be pointed at another config.
 */
export function checkLintFlags(): void {
	for (const rel of firstPartyFiles()) {
		if (/(^|\/)\.cargo\/config(\.toml)?$/.test(rel)) {
			const text = read(rel);
			if (WRAPPER.test(text)) report(rel, WRAPPED);
			if (LINT_LOWERING.test(text)) report(rel, LOWERED);
			if (text.includes(CONF_DIR)) report(rel, REDIRECTED);
		} else if (rel.endsWith(".sh")) checkLines(rel, read(rel));
	}
	for (const rel of firstPartyFiles()) {
		if (/(^|\/)action\.ya?ml$/.test(rel))
			checkWorkflowNode(rel, Bun.YAML.parse(read(rel)));
	}
	const scripts = (JSON.parse(read("package.json")).scripts ?? {}) as Record<
		string,
		string
	>;
	for (const [name, cmd] of Object.entries(scripts))
		checkLine(`package.json (script ${name})`, cmd);
	for (const file of yamlFiles(".github"))
		checkWorkflowNode(file, Bun.YAML.parse(read(file)));
}
