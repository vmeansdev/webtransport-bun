import { parseRegistry, workflowPathOf } from "../../release-claims.ts";
import {
	fileTextAt,
	type GithubActionsProducer,
	ghJson,
	listRunArtifacts,
	producerPolicyFailures,
	registryTextAt,
	runSourceProblem,
	runWorkflowPath,
} from "../../release-evidence-lib.ts";

export type RunJob = { name?: string; status?: string; conclusion?: string };

/**
 * Provenance for CI evidence: the run is read back from the Actions API,
 * never self-attested. It must be in this repository, be the expected
 * workflow (when one is named), have built the candidate, and have succeeded.
 * The one exception is the run packaging its own evidence (the release
 * workflow's evidence-assets job): it is still in progress, so it must be this
 * very process's run (GITHUB_RUN_ID/GITHUB_SHA/GITHUB_REPOSITORY) and every
 * job that has finished so far must have succeeded. The named artifact must
 * be listed on the run exactly once, with a digest; that identity is recorded
 * and re-checked by verify.
 */
export function verifiedRunProducer(
	root: string,
	repository: string,
	runId: string,
	workflow: string | undefined,
	commit: string,
	status: string,
	artifactName: string,
	claimIds: string[],
): GithubActionsProducer {
	const run = ghJson(
		[
			"run",
			"view",
			runId,
			"--repo",
			repository,
			"--json",
			"databaseId,event,headSha,status,conclusion,workflowName,attempt,jobs",
		],
		root,
	) as {
		databaseId: number;
		event: string;
		headSha: string;
		status: string;
		conclusion: string;
		workflowName: string;
		attempt: number;
		jobs?: RunJob[];
	};
	if (String(run.databaseId) !== runId)
		throw new Error(`run ${runId} could not be read back`);
	if (workflow !== undefined && run.workflowName !== workflow)
		throw new Error(
			`run ${runId} is workflow ${run.workflowName}, not ${workflow}`,
		);
	const sourceProblem = runSourceProblem(run, commit);
	if (sourceProblem) throw new Error(`run ${runId} ${sourceProblem}`);
	const path = runWorkflowPath(repository, runId, root);
	if (run.status === "completed") {
		if (status === "passed" && run.conclusion !== "success")
			throw new Error(
				`run ${runId} concluded ${run.conclusion}; it cannot be passed evidence`,
			);
	} else {
		const self =
			run.status === "in_progress" &&
			run.workflowName === "release" &&
			workflowPathOf(path) === ".github/workflows/release.yml" &&
			process.env.GITHUB_RUN_ID === runId &&
			process.env.GITHUB_SHA === commit &&
			process.env.GITHUB_REPOSITORY === repository;
		if (!self)
			throw new Error(
				`run ${runId} is ${run.status}; only a completed run, or the in-progress release run packaging its own evidence, can be a producer`,
			);
		const failed = (run.jobs ?? []).filter(
			(job) =>
				job.status === "completed" &&
				job.conclusion !== "success" &&
				job.conclusion !== "skipped",
		);
		if (failed.length > 0)
			throw new Error(`run ${runId} has ${failed.length} unsuccessful job(s)`);
	}
	const listed = listRunArtifacts(repository, runId, root).filter(
		(artifact) => artifact.name === artifactName,
	);
	const artifact = listed[0];
	if (listed.length !== 1 || !artifact)
		throw new Error(
			`run ${runId} lists ${listed.length} artifact(s) named ${artifactName}; expected exactly one`,
		);
	if (artifact.expired) throw new Error(`artifact ${artifactName} has expired`);
	if (!artifact.digest || !/^sha256:[0-9a-f]{64}$/.test(artifact.digest))
		throw new Error(`artifact ${artifactName} has no sha256 digest`);
	// Producer policy from the registry pinned at the candidate: the run must
	// be the registered workflow file (reviewed content), with the registered
	// job having succeeded, and the artifact must carry a registered name.
	const registry = parseRegistry(registryTextAt(root, commit));
	const claims = claimIds.map((id) => {
		const claim = registry.claims.find((c) => c.id === id);
		if (!claim)
			throw new Error(`claim ${id} is not in the candidate's claim registry`);
		return claim;
	});
	const refused = producerPolicyFailures(
		claims,
		{ path, artifact: artifactName, jobs: run.jobs },
		(file) => fileTextAt(root, commit, file),
	);
	if (refused.length > 0)
		throw new Error(
			`run ${runId} is not a registered producer:\n - ${refused.join("\n - ")}`,
		);
	return {
		kind: "github-actions",
		repository,
		workflow: run.workflowName,
		workflowPath: workflowPathOf(path),
		runId: Number(runId),
		runAttempt: run.attempt,
		url: `https://github.com/${repository}/actions/runs/${runId}`,
		headSha: run.headSha,
		artifact: { id: artifact.id, name: artifact.name, digest: artifact.digest },
	};
}
