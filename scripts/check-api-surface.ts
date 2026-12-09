#!/usr/bin/env bun
/**
 * Declaration snapshot gate. Emits the package's `.d.ts` files in memory,
 * takes the files reachable from each `exports` entry point, normalizes them
 * and compares the result with the committed reports in docs/api-surface/.
 * Any difference in an exported type, an option, a signature or an
 * `@experimental` / `@deprecated` / `@internal` tag fails the check.
 *
 *   bun scripts/check-api-surface.ts           check
 *   bun scripts/check-api-surface.ts --update  accept the current surface
 */

import { dirname, join, resolve } from "node:path";
import {
	buildReports,
	compareReports,
	writeReports,
} from "./checks/api-surface/reports.ts";

export { unifiedDiff } from "./checks/api-surface/diff.ts";
export {
	normalizeDeclaration,
	reachableFiles,
} from "./checks/api-surface/normalize.ts";
export {
	buildReports,
	compareReports,
	reportName,
	writeReports,
} from "./checks/api-surface/reports.ts";

export const UPDATE_COMMAND = "bun scripts/check-api-surface.ts --update";

if (import.meta.main) {
	const root = resolve(dirname(Bun.fileURLToPath(import.meta.url)), "..");
	const packageDir = join(root, "packages", "webtransport");
	const reportDir = join(root, "docs", "api-surface");
	const current = buildReports(packageDir);
	if (process.argv.includes("--update")) {
		writeReports(reportDir, current);
		console.log(
			`api surface: wrote ${current.size} reports to docs/api-surface/`,
		);
	} else {
		const diffs = compareReports(reportDir, current);
		if (diffs.length > 0) {
			process.stdout.write(diffs.join("\n"));
			console.error(
				`\napi surface: the public declarations changed. If the change is intended, accept it with:\n  ${UPDATE_COMMAND}\nand commit docs/api-surface/ with it.`,
			);
			process.exit(1);
		}
		console.log(
			`api surface: ${current.size} entry points match docs/api-surface/`,
		);
	}
}
