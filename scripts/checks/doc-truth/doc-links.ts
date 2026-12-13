import { existsSync, readdirSync, readFileSync } from "node:fs";
import { dirname, relative, resolve } from "node:path";
import { AGENTS_PATH, DOCS_DIR, ROOT } from "./inputs.ts";
import { report } from "./report.ts";

export const AGENTS_MAX_LINES = 100;
export const SKIPPED_DOC_DIRS = new Set(["w3c", "superpowers", "setup"]);

export function listMarkdownDocs(dir: string): string[] {
	if (!existsSync(dir)) return [];
	const out: string[] = [];
	for (const entry of readdirSync(dir, { withFileTypes: true })) {
		if (entry.isDirectory()) {
			if (SKIPPED_DOC_DIRS.has(entry.name)) continue;
			out.push(...listMarkdownDocs(resolve(dir, entry.name)));
		} else if (entry.isFile() && entry.name.endsWith(".md")) {
			out.push(resolve(dir, entry.name));
		}
	}
	return out.sort();
}

export function stripCodeForLinkScan(markdown: string): string {
	return markdown.replace(/```[\s\S]*?```/g, "").replace(/`[^`\n]+`/g, "");
}

export function checkDocCrossLinks(): void {
	const files: string[] = [];
	if (existsSync(AGENTS_PATH)) {
		files.push(AGENTS_PATH);
		const agentsText = readFileSync(AGENTS_PATH, "utf8");
		const separators = agentsText.split("\n").length - 1;
		const lineCount =
			separators +
			(agentsText.length > 0 && !agentsText.endsWith("\n") ? 1 : 0);
		if (lineCount > AGENTS_MAX_LINES) {
			report(
				relative(ROOT, AGENTS_PATH),
				`has ${lineCount} lines (max ${AGENTS_MAX_LINES}). Keep AGENTS.md as a concise table of contents: move detailed rules into docs/ and link to them here.`,
			);
		}
	}
	files.push(...listMarkdownDocs(DOCS_DIR));

	const linkPattern = /!?\[[^\]]*\]\(([^)\s]+)(?:\s+"[^"]*")?\)/g;
	for (const filePath of files) {
		const raw = readFileSync(filePath, "utf8");
		const stripped = stripCodeForLinkScan(raw);
		const location = relative(ROOT, filePath);
		for (const match of stripped.matchAll(linkPattern)) {
			const href = match[1];
			if (!href || /^(?:https?:|mailto:|#)/i.test(href)) continue;
			const targetPart = href.split("#")[0]?.split("?")[0] ?? "";
			if (!targetPart) continue;
			const resolved = targetPart.startsWith("/")
				? resolve(ROOT, targetPart.slice(1))
				: resolve(dirname(filePath), targetPart);
			const relToRoot = relative(ROOT, resolved);
			if (relToRoot.startsWith("..") || relToRoot === "..") {
				report(
					location,
					`relative link "${href}" escapes the repository root. Point to a tracked repo path or use a full URL.`,
				);
				continue;
			}
			if (!existsSync(resolved)) {
				report(
					location,
					`broken relative link "${href}" (resolved to ${relToRoot}). Fix the target path or remove the stale reference.`,
				);
			}
		}
	}
}
