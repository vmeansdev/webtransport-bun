import { createHash } from "node:crypto";

import { isObject } from "./proof-helpers.ts";
import type { RegisteredClaim } from "./types.ts";

// ---------------------------------------------------------------------------
// Producer policy

export function sha256Text(text: string): string {
	return createHash("sha256").update(text).digest("hex");
}

/** An artifact-name glob (`*` = any run of name characters) as a RegExp. */
export function artifactGlob(glob: string): RegExp {
	return new RegExp(
		`^${glob
			.split("*")
			.map((part) => part.replace(/[.+?^${}()|[\]\\]/g, "\\$&"))
			.join("[A-Za-z0-9._-]*")}$`,
	);
}

/** A workflow string template: each `${{ expression }}` stands for any text. */
export function templatePattern(template: string): RegExp {
	return new RegExp(
		`^${template
			.split(/\$\{\{[^}]*\}\}/)
			.map((part) => part.replace(/[.+?^${}()|[\]\\]/g, "\\$&"))
			.join(".+")}$`,
	);
}

type WorkflowJob = {
	name?: unknown;
	steps?: { uses?: unknown; with?: Record<string, unknown> }[];
};

export function parseWorkflow(text: string): Record<string, WorkflowJob> {
	const parsed = Bun.YAML.parse(text) as unknown;
	const jobs = isObject(parsed) ? parsed.jobs : undefined;
	return isObject(jobs) ? (jobs as Record<string, WorkflowJob>) : {};
}

/** How the Actions API names a job's runs: its `name:` (or id), with a
 * ` (matrix values)` suffix for matrix jobs whose name has no expression. */
export function jobDisplayPattern(id: string, job: WorkflowJob): RegExp {
	const base = typeof job.name === "string" ? job.name : id;
	const core = templatePattern(base).source.slice(1, -1);
	return new RegExp(`^${core}(?: \\(.+\\))?$`);
}

/** Names of the artifacts a job uploads (workflow templates). */
export function jobArtifactTemplates(job: WorkflowJob): string[] {
	return (Array.isArray(job.steps) ? job.steps : [])
		.filter(
			(step) =>
				isObject(step) &&
				typeof step.uses === "string" &&
				step.uses.startsWith("actions/upload-artifact@"),
		)
		.map((step) => step.with?.name)
		.filter((name): name is string => typeof name === "string");
}

export type ProducingRun = {
	/** The run's workflow file as the Actions API reports it (`path`). */
	path: string;
	artifact: string;
	jobs: { name?: string; status?: string; conclusion?: string }[];
};

/** Normalise the API's `path` (`.github/workflows/x.yml@refs/...`). */
export function workflowPathOf(path: string): string {
	const at = path.indexOf("@");
	return at === -1 ? path : path.slice(0, at);
}

/**
 * Why `run` is not an accepted producer for `claim`, or [] when one of the
 * claim's registered producers accepts it. `workflowAt` returns a workflow
 * file's text at the candidate commit (undefined when it does not exist).
 */
export function producerPolicyProblems(
	claim: RegisteredClaim,
	run: ProducingRun,
	workflowAt: (path: string) => string | undefined,
): string[] {
	const policies = claim.producers ?? [];
	if (policies.length === 0)
		return [`claim ${claim.id} has no registered CI producer`];
	const path = workflowPathOf(run.path);
	const rejected: string[] = [];
	for (const policy of policies) {
		const why: string[] = [];
		if (path !== policy.workflow)
			why.push(
				`run workflow is ${path || "<unknown>"}, not ${policy.workflow}`,
			);
		if (!artifactGlob(policy.artifact).test(run.artifact))
			why.push(`artifact ${run.artifact} does not match ${policy.artifact}`);
		const text = why.length === 0 ? workflowAt(policy.workflow) : undefined;
		if (why.length === 0 && text === undefined)
			why.push(`${policy.workflow} does not exist at the candidate`);
		if (text !== undefined) {
			if (sha256Text(text) !== policy.workflowSha256)
				why.push(
					`${policy.workflow} at the candidate is not the reviewed workflow (sha256 differs from the registry)`,
				);
			const jobs = parseWorkflow(text);
			const ran: typeof run.jobs = [];
			for (const id of policy.jobs) {
				const job = jobs[id];
				if (!job) {
					why.push(`${policy.workflow} has no job ${id}`);
					continue;
				}
				const pattern = jobDisplayPattern(id, job);
				ran.push(...run.jobs.filter((j) => pattern.test(String(j.name ?? ""))));
			}
			if (ran.length === 0)
				why.push(`no ${policy.jobs.join("/")} job ran in the run`);
			else if (
				ran.some(
					(job) => job.status !== "completed" || job.conclusion !== "success",
				)
			)
				why.push(
					`a ${policy.jobs.join("/")} job did not complete successfully`,
				);
		}
		if (why.length === 0) return [];
		rejected.push(`${policy.workflow}: ${why.join("; ")}`);
	}
	return [
		`claim ${claim.id} does not accept this producer (${rejected.join(" | ")})`,
	];
}
