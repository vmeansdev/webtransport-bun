import { describe, expect, it } from "bun:test";
import { spawnSync } from "node:child_process";
import { readdirSync, readFileSync } from "node:fs";
import { join } from "node:path";

const PROJECT_ROOT = join(import.meta.dir, "..", "..", "..", "..");
const WORKFLOWS = join(PROJECT_ROOT, ".github", "workflows");
const SCRIPT_PATH =
	/(?:^|[\s"'=])(?:\.\/)?((?:scripts|tools|packages|crates|examples)\/[\w./-]+\.(?:ts|mts|js|mjs|cjs|sh|py))\b/g;

describe("workflow script paths", () => {
	it("every repository script a workflow names is tracked", () => {
		const tracked = new Set(
			spawnSync("git", ["ls-files"], { cwd: PROJECT_ROOT, encoding: "utf8" })
				.stdout.split("\n")
				.filter(Boolean),
		);
		expect(tracked.size).toBeGreaterThan(0);
		const missing: string[] = [];
		let named = 0;
		for (const file of readdirSync(WORKFLOWS).filter((f) =>
			/\.ya?ml$/.test(f),
		)) {
			const text = readFileSync(join(WORKFLOWS, file), "utf8");
			for (const match of text.matchAll(SCRIPT_PATH)) {
				const path = match[1] as string;
				named += 1;
				if (!tracked.has(path)) missing.push(`${file}: ${path}`);
			}
		}
		expect(named).toBeGreaterThan(20);
		expect(missing).toEqual([]);
	});
});

type Workflow = {
	on?: Record<string, unknown>;
	jobs?: Record<string, { steps?: Array<{ run?: string }> }>;
};

describe("pull-request gates", () => {
	it("compile-check the fuzz targets, whose own workflow runs only on a schedule", () => {
		const runsOnPullRequests: string[] = [];
		for (const file of readdirSync(WORKFLOWS).filter((f) =>
			/\.ya?ml$/.test(f),
		)) {
			const workflow = Bun.YAML.parse(
				readFileSync(join(WORKFLOWS, file), "utf8"),
			) as Workflow;
			if (!workflow.on || !("pull_request" in workflow.on)) continue;
			for (const job of Object.values(workflow.jobs ?? {})) {
				for (const step of job.steps ?? []) {
					if (step.run) runsOnPullRequests.push(step.run);
				}
			}
		}
		expect(
			runsOnPullRequests.some((run) =>
				/^\s*cargo check --locked --manifest-path tools\/fuzz\/Cargo\.toml --bins\s*$/m.test(
					run,
				),
			),
		).toBe(true);
	});
});
