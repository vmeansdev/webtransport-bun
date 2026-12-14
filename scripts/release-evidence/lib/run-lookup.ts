import {
	producerPolicyProblems,
	type RegisteredClaim,
} from "../../release-claims.ts";
import { ghJson, runGit } from "./gh-git.ts";
import { isObject } from "./manifest-shape.ts";

export type RunView = {
	headSha?: string;
	event?: string;
	status?: string;
	conclusion?: string;
	workflowName?: string;
	jobs?: { name?: string; status?: string; conclusion?: string }[];
	path?: string;
	artifacts?: ListedArtifact[];
};

/** The registered producers check out the event SHA on these triggers (the
 * IWA and soak dispatches also verify their explicit candidate checkout).
 * A pull request's API headSha identifies its source branch, while the
 * reviewed test and coverage jobs build GitHub's synthetic merge instead. */
export function runSourceProblem(
	run: Pick<RunView, "event" | "headSha">,
	commit: string,
): string | undefined {
	if (run.headSha !== commit)
		return `built ${String(run.headSha)}, not the candidate ${commit}`;
	if (
		run.event !== "push" &&
		run.event !== "workflow_dispatch" &&
		run.event !== "schedule"
	)
		return `event ${run.event ?? "<unknown>"} does not establish an exact candidate checkout; use a push, workflow_dispatch or schedule run at the candidate`;
}

/** The run's workflow file path from the Actions API (`path`); the display
 * name is not an identity, the file is. */
export function runWorkflowPath(
	repository: string,
	runId: string,
	root: string,
): string {
	const value = ghJson(
		["api", `repos/${repository}/actions/runs/${runId}`],
		root,
	);
	const path = isObject(value) ? value.path : undefined;
	if (typeof path !== "string" || path.length === 0)
		throw new Error(`run ${runId} workflow path could not be read`);
	return path;
}

/** A file's text at `commit`, or undefined when it does not exist there. */
export function fileTextAt(
	root: string,
	commit: string,
	path: string,
): string | undefined {
	const result = runGit(["show", `${commit}:${path}`], root);
	return result.status === 0 ? result.stdout : undefined;
}

/** The registered producer policy check for every claim an entry serves. */
export function producerPolicyFailures(
	claims: RegisteredClaim[],
	run: { path: string; artifact: string; jobs: RunView["jobs"] },
	workflowAt: (path: string) => string | undefined,
): string[] {
	return claims.flatMap((claim) =>
		producerPolicyProblems(
			claim,
			{ path: run.path, artifact: run.artifact, jobs: run.jobs ?? [] },
			workflowAt,
		),
	);
}

export type ListedArtifact = {
	id: number;
	name: string;
	digest: string | null;
	expired?: boolean;
};

/** The run's artifact listing from the Actions API (metadata, including the
 * digest, outlives the artifact's retention). */
export function listRunArtifacts(
	repository: string,
	runId: string,
	root: string,
): ListedArtifact[] {
	const value = ghJson(
		["api", `repos/${repository}/actions/runs/${runId}/artifacts?per_page=100`],
		root,
	);
	const artifacts = isObject(value) ? value.artifacts : undefined;
	if (!Array.isArray(artifacts))
		throw new Error(`run ${runId} artifact listing could not be read`);
	return artifacts.filter(isObject).map((artifact) => ({
		id: Number(artifact.id),
		name: String(artifact.name),
		digest: typeof artifact.digest === "string" ? artifact.digest : null,
		expired: artifact.expired === true,
	}));
}
