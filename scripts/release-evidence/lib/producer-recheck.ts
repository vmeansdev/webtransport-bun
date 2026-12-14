import { existsSync, readFileSync } from "node:fs";
import { join } from "node:path";
import {
	type ClaimRegistry,
	type RegisteredClaim,
	workflowPathOf,
} from "../../release-claims.ts";
import { ghJson, runGh } from "./gh-git.ts";
import {
	fileTextAt,
	listRunArtifacts,
	producerPolicyFailures,
	type RunView,
	runSourceProblem,
	runWorkflowPath,
} from "./run-lookup.ts";
import type { ManifestEntry } from "./types.ts";

/** Re-check a GitHub Actions producer against the Actions API. */
export function producerFailures(
	entry: ManifestEntry,
	repository: string,
	root: string,
	cache: Map<string, RunView | Error>,
	registry: ClaimRegistry | undefined,
): string[] {
	const producer = entry.producer;
	if (producer.kind !== "github-actions") return [];
	if (producer.repository !== repository)
		return [
			`evidence ${entry.id} was produced in ${producer.repository}, not ${repository}`,
		];
	const key = String(producer.runId);
	let run = cache.get(key);
	if (!run) {
		try {
			run = ghJson(
				[
					"run",
					"view",
					key,
					"--repo",
					repository,
					"--json",
					"event,headSha,status,conclusion,workflowName,jobs",
				],
				root,
			) as RunView;
			run.path = runWorkflowPath(repository, key, root);
			run.artifacts = listRunArtifacts(repository, key, root);
		} catch (error) {
			run = error instanceof Error ? error : new Error(String(error));
		}
		cache.set(key, run);
	}
	if (run instanceof Error)
		return [`evidence ${entry.id}: producing run ${key} could not be read`];
	const failures: string[] = [];
	const sourceProblem = runSourceProblem(run, entry.commit);
	if (sourceProblem)
		failures.push(`evidence ${entry.id}: run ${key} ${sourceProblem}`);
	if (run.workflowName !== producer.workflow)
		failures.push(
			`evidence ${entry.id}: run ${key} is workflow ${String(run.workflowName)}, not ${producer.workflow}`,
		);
	if (workflowPathOf(run.path ?? "") !== producer.workflowPath)
		failures.push(
			`evidence ${entry.id}: run ${key} ran ${String(run.path)}, not ${producer.workflowPath}`,
		);
	// The registry pinned at the candidate decides which workflow, job and
	// artifact may produce each claim; a successful run of anything else is
	// not evidence.
	if (registry) {
		const claims = entry.claimIds
			.map((id) => registry.claims.find((claim) => claim.id === id))
			.filter((claim): claim is RegisteredClaim => claim !== undefined);
		for (const problem of producerPolicyFailures(
			claims,
			{
				path: run.path ?? "",
				artifact: producer.artifact.name,
				jobs: run.jobs,
			},
			(path) => fileTextAt(root, entry.commit, path),
		))
			failures.push(`evidence ${entry.id}: ${problem}`);
	}
	if (
		entry.status === "passed" &&
		(run.status !== "completed" || run.conclusion !== "success")
	)
		failures.push(
			`evidence ${entry.id}: run ${key} did not complete successfully`,
		);
	const listed = (run.artifacts ?? []).filter(
		(artifact) => artifact.id === producer.artifact.id,
	);
	if (
		listed.length !== 1 ||
		listed[0]?.name !== producer.artifact.name ||
		listed[0]?.digest !== producer.artifact.digest
	)
		failures.push(
			`evidence ${entry.id}: artifact ${producer.artifact.name} (${producer.artifact.id}) is not in run ${key} with the recorded digest`,
		);
	return failures;
}

export function downloadAsset(
	repo: string,
	tag: string,
	name: string,
	dir: string,
	root: string,
): Uint8Array | undefined {
	const download = runGh(
		[
			"release",
			"download",
			tag,
			"--repo",
			repo,
			"--dir",
			dir,
			"--pattern",
			name,
			"--clobber",
		],
		root,
	);
	const path = join(dir, name);
	if (download.status !== 0 || !existsSync(path)) return undefined;
	return new Uint8Array(readFileSync(path));
}
