#!/usr/bin/env bun

import { WORKFLOW_DIR } from "./checks/actions-pinned/paths.ts";
import { scanWorkflow } from "./checks/actions-pinned/scan-workflow.ts";
import { workflowFiles } from "./checks/actions-pinned/workflow-files.ts";

const files = workflowFiles();
if (files.length === 0) {
	console.error(`No workflow files found under ${WORKFLOW_DIR}`);
	process.exit(1);
}

const violations = files.flatMap(scanWorkflow);
if (violations.length > 0) {
	console.error("GitHub Actions release-policy violations found:");
	for (const violation of violations) {
		console.error(
			`- .github/workflows/${violation.file}:${violation.line} ${violation.message}`,
		);
	}
	process.exit(1);
}

console.log(
	`Actions pin and least-privilege policy passed across ${files.length} workflows.`,
);
