#!/usr/bin/env bun

import {
	CANONICAL_HELPERS,
	MIN_REASON_WORDS,
	TARGETS,
	type WaitHit,
} from "./checks/bounded-waits/config.ts";
import { listTargetFiles } from "./checks/bounded-waits/paths.ts";
import {
	annotatedSites,
	findRawWaits,
} from "./checks/bounded-waits/scanner.ts";

const files = TARGETS.flatMap(listTargetFiles).sort((a, b) =>
	a.localeCompare(b),
);
const violations: WaitHit[] = [];

for (const file of files) {
	const hits = findRawWaits(file);
	violations.push(...hits);
}

if (violations.length > 0) {
	console.error("Unbounded awaited iterator/read operations found:");
	for (const violation of violations) {
		if (violation.kind === "bad-annotation") {
			console.error(
				`- ${violation.file}:${violation.line}:${violation.column} bounded-wait annotation needs a reason: ` +
					`use "// bounded-wait: open-ended - <reason of at least ${MIN_REASON_WORDS} words>"`,
			);
			continue;
		}
		if (violation.kind === "for-await") {
			console.error(
				`- ${violation.file}:${violation.line}:${violation.column} for await loop without deadline guard` +
					(violation.functionName ? ` (in ${violation.functionName})` : ""),
			);
			continue;
		}
		if (violation.kind === "bind") {
			console.error(
				`- ${violation.file}:${violation.line}:${violation.column} ${violation.methodName}.bind() ` +
					`outside canonical bounded helper${violation.functionName ? ` (in ${violation.functionName})` : ""}`,
			);
			continue;
		}
		if (violation.kind === "alias") {
			console.error(
				`- ${violation.file}:${violation.line}:${violation.column} alias for ${violation.methodName}() ` +
					`outside canonical bounded helper${violation.functionName ? ` (in ${violation.functionName})` : ""}`,
			);
			continue;
		}
		console.error(
			`- ${violation.file}:${violation.line}:${violation.column} ${violation.methodName}() ` +
				`outside canonical bounded helper${violation.functionName ? ` (in ${violation.functionName})` : ""}`,
		);
	}
	process.exit(1);
}

const annotatedSummary = [...annotatedSites]
	.sort(([a], [b]) => a.localeCompare(b))
	.map(([file, count]) => `${file}: ${count} annotated open-ended`);
console.log(
	`Bounded wait scan passed across ${files.length} test files with ${CANONICAL_HELPERS.size} canonical helper files.`,
);
for (const line of annotatedSummary) {
	console.log(line);
}
