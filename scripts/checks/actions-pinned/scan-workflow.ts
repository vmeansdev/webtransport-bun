import { readFileSync } from "node:fs";
import { basename } from "node:path";
import { actionPinViolation } from "./action-pins.ts";
import { ANY_PUBLISH, isPlainEcho } from "./publish-commands.ts";
import { validatePublishHandoff } from "./publish-handoff.ts";
import {
	commandVersionViolation,
	exactVersionViolation,
	iwaPackagingToolsViolation,
} from "./tool-versions.ts";
import type { Violation } from "./types.ts";
import {
	hasPermission,
	jobBlocks,
	logicalCommands,
	stepBlocks,
	stepRun,
} from "./workflow-blocks.ts";
import { scalar } from "./workflow-files.ts";

export function scanWorkflow(path: string): Violation[] {
	const file = basename(path);
	const lines = readFileSync(path, "utf8").split(/\r?\n/);
	const violations: Violation[] = [];
	const add = (line: number, message: string) =>
		violations.push({ file, line: line + 1, message });

	for (let index = 0; index < lines.length; index += 1) {
		const line = lines[index] ?? "";
		const uses = /^\s*(?:-\s*)?uses:\s*(.+?)\s*$/.exec(line)?.[1];
		if (uses) {
			const request = scalar(uses);
			const message = actionPinViolation(request);
			if (message) add(index, `${message}: ${request}`);
		}

		const version =
			/^\s*(bun-version|node-version|deno-version|python-version|toolchain):\s*(.+?)\s*$/.exec(
				line,
			);
		if (version?.[1] && version[2]) {
			const message = exactVersionViolation(version[1], version[2], lines);
			if (message) add(index, message);
		}

		if (/^\s*permissions:\s*(?:write-all|write)\s*(?:#.*)?$/i.test(line)) {
			add(index, "permissions must be an explicit least-privilege mapping");
		}
		if (
			/^ {2}(?:contents|packages|actions|security-events|pages|deployments|id-token):\s*write\s*(?:#.*)?$/.test(
				line,
			)
		) {
			add(index, "write permission must be scoped to the one job that uses it");
		}
		if (
			/^\s*(?:NPM_TOKEN|NODE_AUTH_TOKEN):|secrets\.(?:NPM_TOKEN|NODE_AUTH_TOKEN|NPMJS_TOKEN)/.test(
				line,
			)
		) {
			add(
				index,
				"npm publishing must use trusted publishing, not a long-lived token",
			);
		}
		if (
			/\bcargo install (?:cargo-audit|wasm-bindgen-cli|cargo-llvm-cov|cargo-fuzz)\b/.test(
				line,
			) &&
			!/--version\s+\d+\.\d+\.\d+/.test(line)
		) {
			const tool =
				/\bcargo install (cargo-audit|wasm-bindgen-cli|cargo-llvm-cov|cargo-fuzz)\b/.exec(
					line,
				)?.[1] ?? "release tooling";
			add(index, `${tool} installs must include an exact --version`);
		}
		if (
			/@napi-rs\/cli\b/.test(line) &&
			/\b(?:bunx|npx|bun\s+(?:x|add)|npm\s+(?:i|install)|yarn\s+add|pnpm\s+add)\b/.test(
				line,
			) &&
			!/@napi-rs\/cli@\d+\.\d+\.\d+\b/.test(line)
		) {
			add(index, "@napi-rs/cli invocations must use an exact pinned version");
		}
		if (
			/\b(?:bunx|npx)\s+playwright\b/.test(line) &&
			!/playwright@\d+\.\d+\.\d+/.test(line)
		) {
			add(
				index,
				"Playwright invoked outside a frozen install must use an exact version",
			);
		}
		const commandVersionMessage = commandVersionViolation(line);
		if (commandVersionMessage) add(index, commandVersionMessage);
		const iwaToolsMessage = iwaPackagingToolsViolation(line);
		if (iwaToolsMessage) add(index, iwaToolsMessage);
	}

	const jobs = jobBlocks(lines);
	if (file === "publish.yml" || file === "publish.yaml") {
		validatePublishHandoff(lines, jobs, add);
	}

	for (const job of jobs) {
		const block = lines.slice(job.start, job.end + 1);
		const text = block.join("\n");
		for (const step of stepBlocks(lines, job)) {
			const command = stepRun(step);
			if (!/\$\{\{\s*github\.event\.inputs\.[A-Za-z0-9_-]+/.test(command)) {
				continue;
			}
			const relativeLine = step.lines.findIndex((line) =>
				/\$\{\{\s*github\.event\.inputs\.[A-Za-z0-9_-]+/.test(line),
			);
			add(
				step.start + Math.max(relativeLine, 0),
				"workflow_dispatch inputs must pass through step env, not shell run source",
			);
		}
		if (
			/uses:\s*['"]?actions\/checkout@/.test(text) &&
			!hasPermission(block, "contents", "read") &&
			!hasPermission(block, "contents", "write")
		) {
			add(
				job.start,
				`job ${job.name} checks out source and must explicitly grant contents: read`,
			);
		}
		// Only run commands count (step names and comments are prose), joined
		// across shell line continuations.
		const publishesNpm = stepBlocks(lines, job).some((step) =>
			logicalCommands(step).some(
				(command) => !isPlainEcho(command) && ANY_PUBLISH.test(command),
			),
		);
		if (publishesNpm) {
			if (!hasPermission(block, "id-token", "write")) {
				add(job.start, `publish job ${job.name} must grant id-token: write`);
			}
			if (!hasPermission(block, "contents", "read")) {
				add(
					job.start,
					`publish job ${job.name} must explicitly grant contents: read`,
				);
			}
			if (
				!/\b(?:npm\s+stage|npm|bun)\s+publish\b[^\n]*--provenance\b/.test(text)
			) {
				add(
					job.start,
					`publish job ${job.name} must publish with --provenance`,
				);
			}
			if (
				!/\bnpm\s+install\s+(?:--global|-g)\s+npm@\d+\.\d+\.\d+\b/.test(text)
			) {
				add(
					job.start,
					`publish job ${job.name} must install an exact npm CLI version`,
				);
			}
		}

		for (let offset = 0; offset < block.length; offset += 1) {
			const line = block[offset] ?? "";
			const writeScope =
				/^\s{4,}(contents|packages|actions|security-events|pages|deployments):\s*write\s*(?:#.*)?$/.exec(
					line,
				)?.[1];
			if (!writeScope) continue;
			const allowed =
				(writeScope === "contents" &&
					// scripts/release-evidence.ts upload is a `gh release upload`
					// wrapper that attaches scrubbed evidence to a pre-release.
					/(?:softprops\/action-gh-release|\bgh\s+release\b|\bbun\s+scripts\/release-evidence\.ts\s+upload\b[\s\S]*?--execute\b)/.test(
						text,
					)) ||
				(writeScope === "packages" &&
					/(?:docker\/build-push-action|\bdocker\s+push\b)/.test(text)) ||
				(writeScope === "security-events" &&
					/github\/codeql-action/.test(text)) ||
				(writeScope === "pages" && /actions\/deploy-pages/.test(text)) ||
				(writeScope === "deployments" && /\bdeployment\b/i.test(text));
			if (!allowed)
				add(
					job.start + offset,
					`${writeScope}: write is not justified by this job`,
				);
		}
	}

	return violations;
}
