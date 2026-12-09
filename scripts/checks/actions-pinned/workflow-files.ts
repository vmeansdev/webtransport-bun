import { existsSync, readdirSync } from "node:fs";
import { resolve } from "node:path";
import { WORKFLOW_DIR } from "./paths.ts";

export function scalar(value: string): string {
	return value
		.trim()
		.replace(/\s+#.*$/, "")
		.replace(/^['"]|['"]$/g, "");
}

export function workflowFiles(): string[] {
	if (!existsSync(WORKFLOW_DIR)) return [];
	return readdirSync(WORKFLOW_DIR)
		.filter((name) => name.endsWith(".yml") || name.endsWith(".yaml"))
		.sort()
		.map((name) => resolve(WORKFLOW_DIR, name));
}
